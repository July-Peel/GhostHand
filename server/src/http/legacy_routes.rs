//! 补齐附录 A 全部 49 条旧版 v1 兼容路由处理器（方法文件仅含业务逻辑，不混放模型定义）。

use std::convert::Infallible;
use std::fs;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path as AxumPath, Query, State, WebSocketUpgrade};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::stream;
use gh_protocol::{new_id, now_unix_ms, sha256_hex, token_hash, MessageType, MAX_MUSIC_SCRIPT};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

use crate::fleet::terminal::{
    parse_terminal_shell, relay_direct_ssh_terminal_websocket, relay_terminal_websocket,
    relay_terminal_websocket_for,
};
use crate::fleet::terminal_models::TerminalWsQuery;
use crate::http::agent_auth::{
    extract_bearer_token, is_install_origin_allowed, verify_agent_credentials,
};
use crate::http::agent_auth_models::{AgentAuth, InstallKeyAuth};
use crate::http::errors::ApiError;
use crate::http::legacy_models::{
    DeviceRdpStatusResponse, FetchLlmModelsRequest, MusicDeviceSyncSummary, MusicScriptFetchQuery,
    PushMusicSourcesRequest, TtsSynthesizeRequest, UpdateMusicSourceRequest,
    UpdateRdpConfigRequest, UpdateSshConfigRequest,
};
use crate::http::session::{AppState, AuthSession, McpAuth, RecentSession};
use crate::integrations::handle_mcp_jsonrpc;
use crate::music::load_effective_tts_config;
use crate::workbench::attachments;

/// 构建并挂载附录 A 全部 49 条旧版 v1 兼容路由。
pub fn build_legacy_v1_router() -> Router<AppState> {
    Router::new()
        // 1. 模型与 MCP（POST/GET/DELETE /api/mcp 合并注册于 router.rs，避免 Axum merge 同路径冲突）
        .route("/api/settings/llm/models", post(post_llm_models))
        .route("/api/mcp/sse", get(get_mcp_sse))
        .route("/api/mcp/message", post(post_mcp_message))
        // 2. 消息附件（3 条）
        .route("/api/upload", post(post_agent_upload))
        .route("/api/attachments/:id/content", get(get_attachment_content))
        .route("/api/attachments/:id/thumb", get(get_attachment_thumb))
        // 3. 配对文件与安装分发（13 条）
        .route("/api/pairing/windows/files", get(get_pairing_windows_files))
        .route(
            "/api/pairing/windows/files/:name",
            post(post_pairing_windows_file).layer(axum::extract::DefaultBodyLimit::max(
                crate::agents::MAX_INSTALLER_FILE_SIZE,
            )),
        )
        .route("/api/pairing/linux/files", get(get_pairing_linux_files))
        .route(
            "/api/pairing/linux/files/:name",
            post(post_pairing_linux_file).layer(axum::extract::DefaultBodyLimit::max(
                crate::agents::MAX_INSTALLER_FILE_SIZE,
            )),
        )
        .route("/api/pairing/android/files", get(get_pairing_android_files))
        .route(
            "/api/pairing/android/files/:name",
            post(post_pairing_android_file).layer(axum::extract::DefaultBodyLimit::max(
                crate::agents::MAX_INSTALLER_FILE_SIZE,
            )),
        )
        .route(
            "/api/pairing/android/download/:name",
            get(get_pairing_android_download),
        )
        .route(
            "/api/agent/install/windows/install.ps1",
            get(get_windows_install_ps1),
        )
        .route(
            "/api/agent/install/windows/manifest",
            get(get_windows_install_manifest),
        )
        .route(
            "/api/agent/install/windows/files/:name",
            get(get_windows_install_file),
        )
        .route(
            "/api/agent/install/linux/install.sh",
            get(get_linux_install_sh),
        )
        .route(
            "/api/agent/install/linux/manifest",
            get(get_linux_install_manifest),
        )
        .route(
            "/api/agent/install/linux/files/:name",
            get(get_linux_install_file),
        )
        // 4. 终端、浏览器与 RDP（10 条）
        .route(
            "/api/devices/:device/terminal/ws",
            get(get_device_terminal_ws),
        )
        .route(
            "/api/devices/:device/browser-extension",
            get(get_browser_extension).post(post_browser_extension),
        )
        .route("/api/devices/:device/rdp", get(get_device_rdp))
        .route(
            "/api/devices/:device/rdp/config",
            post(post_device_rdp_config),
        )
        .route(
            "/api/devices/:device/rdp/preflight",
            post(post_device_rdp_preflight),
        )
        .route(
            "/api/devices/:device/rdp/unlock",
            post(post_device_rdp_unlock),
        )
        .route("/api/devices/:device/rdp/lock", post(post_device_rdp_lock))
        .route(
            "/api/agent/rdp/:operation/credential",
            post(post_agent_rdp_credential),
        )
        .route(
            "/api/agent/components/freerdp",
            get(get_agent_freerdp_component),
        )
        // 5. 升级与日志（5 条）
        .route(
            "/api/devices/:device/logs/:operation",
            get(get_device_operation_log),
        )
        .route("/api/agent/releases/:release", get(get_agent_release_file))
        .route(
            "/api/agent/core-updates/:release",
            get(get_agent_core_update_file),
        )
        .route(
            "/api/agent/logs/:operation/ticket",
            post(post_agent_log_ticket),
        )
        .route(
            "/api/agent/logs/:operation/upload",
            post(post_agent_log_upload).layer(axum::extract::DefaultBodyLimit::max(
                gh_protocol::MAX_LOG_SIZE,
            )),
        )
        // 6. SSH 管理（3 条）
        .route(
            "/api/devices/:device/ssh/config",
            post(post_device_ssh_config),
        )
        .route(
            "/api/devices/:device/ssh/reconnect",
            post(post_device_ssh_reconnect),
        )
        .route(
            "/api/devices/:device/ssh/disconnect",
            post(post_device_ssh_disconnect),
        )
        // 7. 音源管理与节点同步（8 条）
        .route(
            "/api/music/sources/:id/update",
            post(post_update_music_source).layer(axum::extract::DefaultBodyLimit::max(
                crate::http::limits::MAX_MUSIC_JSON_LIMIT,
            )),
        )
        .route(
            "/api/music/sources/:id/verify",
            post(post_verify_music_source),
        )
        .route(
            "/api/music/sources/:id/delete",
            post(post_delete_music_source),
        )
        .route("/api/music/push", post(post_push_music_sources))
        .route("/api/music/devices", get(get_music_devices))
        .route(
            "/api/devices/:device/music/resync",
            post(post_device_music_resync),
        )
        .route(
            "/api/devices/:device/music/sources/:id/delete",
            post(post_unbind_device_music_source),
        )
        .route(
            "/api/agent/music/sources/:id",
            get(get_agent_music_source_script),
        )
        // 8. TTS（2 条）
        .route("/api/tts/preview", post(post_tts_preview))
        .route("/api/agent/tts/synthesize", post(post_agent_tts_synthesize))
}

/// 向 OpenAI 兼容接口拉取可用模型 ID 列表。
async fn post_llm_models(
    AuthSession(_): AuthSession,
    Json(input): Json<FetchLlmModelsRequest>,
) -> Result<Json<Value>, ApiError> {
    let responses =
        crate::brain::resolve_responses_url(&input.base_url).map_err(ApiError::bad_request)?;
    let base = responses.trim_end_matches("/responses");
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(12))
        .build()
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let mut req = client.get(format!("{base}/models"));
    if !input.api_key.trim().is_empty() {
        req = req.bearer_auth(input.api_key.trim());
    }
    let resp = req
        .send()
        .await
        .map_err(|e| ApiError::bad_request(format!("拉取模型列表失败：{e}")))?;
    if !resp.status().is_success() {
        return Err(ApiError::bad_request(format!(
            "模型接口返回 HTTP {}",
            resp.status().as_u16()
        )));
    }
    let body: Value = resp
        .json()
        .await
        .map_err(|_| ApiError::bad_request("模型接口返回了无法解析的 JSON。"))?;
    let mut models: Vec<&str> = body
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| ApiError::bad_request("模型服务未返回有效的模型列表。"))?
        .iter()
        .filter_map(|m| m.get("id").and_then(Value::as_str))
        .filter(|id| {
            !id.is_empty()
                && id.len() <= 256
                && id.trim() == *id
                && !id.contains(['\r', '\n', '\0'])
        })
        .collect();
    models.sort_unstable();
    models.dedup();
    Ok(Json(json!({ "models": models })))
}

/// 处理 `GET /api/mcp` 流式会话订阅。
pub async fn get_mcp_stream(
    McpAuth { user_id, session }: McpAuth,
    State(state): State<AppState>,
    Query(query): Query<crate::integrations::McpQuery>,
) -> Result<Response, ApiError> {
    use futures_util::StreamExt;
    let (id, rx) = state
        .mcp_streams
        .subscribe(user_id, query.device)
        .await
        .ok_or_else(|| ApiError::service_unavailable("MCP 会话数量已达上限。"))?;
    let init = stream::once(async { Ok::<_, Infallible>(Event::default().comment("ready")) });
    let messages = tokio_stream::wrappers::ReceiverStream::new(rx)
        .map(|data| Ok(Event::default().event("message").data(data)));
    let mut response = Sse::new(init.chain(messages).take_until(async move {
        if let Some(session) = session {
            super::router::session_ended(state, session).await;
        } else {
            std::future::pending::<()>().await;
        }
    }))
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(20)))
        .into_response();
    response.headers_mut().insert(
        "mcp-session-id",
        HeaderValue::from_str(&id).map_err(|_| ApiError::service_unavailable("会话标识无效。"))?,
    );
    response
        .headers_mut()
        .insert("x-accel-buffering", HeaderValue::from_static("no"));
    Ok(response)
}

/// 处理 `DELETE /api/mcp` 结束当前 MCP 会话。
pub async fn delete_mcp_session(
    McpAuth { user_id, .. }: McpAuth,
    State(state): State<AppState>,
    Query(query): Query<crate::integrations::McpQuery>,
    headers: HeaderMap,
) -> StatusCode {
    let id = match headers.get("mcp-session-id") {
        Some(value) => match value.to_str() {
            Ok(id) => id,
            Err(_) => return StatusCode::BAD_REQUEST,
        },
        None => &query.sessionid,
    };
    if id.is_empty() || state.mcp_streams.close(user_id, id).await {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::NOT_FOUND
    }
}

/// 处理旧版 `GET /api/mcp/sse` SSE 入口并下发 `endpoint` 事件。
async fn get_mcp_sse(
    McpAuth { user_id, session }: McpAuth,
    State(state): State<AppState>,
    Query(query): Query<crate::integrations::McpQuery>,
) -> Result<Response, ApiError> {
    use futures_util::StreamExt;
    let (id, rx) = state
        .mcp_streams
        .subscribe(user_id, query.device)
        .await
        .ok_or_else(|| ApiError::service_unavailable("MCP 会话数量已达上限。"))?;
    let init = stream::once(async move {
        Ok::<Event, Infallible>(
            Event::default()
                .event("endpoint")
                .data(format!("/api/mcp/message?sessionid={id}")),
        )
    });
    let messages = tokio_stream::wrappers::ReceiverStream::new(rx)
        .map(|data| Ok(Event::default().event("message").data(data)));
    let mut response = Sse::new(init.chain(messages).take_until(async move {
        if let Some(session) = session {
            super::router::session_ended(state, session).await;
        } else {
            std::future::pending::<()>().await;
        }
    }))
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(20)))
        .into_response();
    response
        .headers_mut()
        .insert("x-accel-buffering", HeaderValue::from_static("no"));
    Ok(response)
}

async fn post_mcp_message(
    McpAuth { user_id, .. }: McpAuth,
    State(state): State<AppState>,
    Query(query): Query<crate::integrations::McpQuery>,
    Json(body): Json<Value>,
) -> Result<Response, ApiError> {
    if query.sessionid.is_empty() {
        return Ok(
            match handle_mcp_jsonrpc(&state, user_id, body, &query.device).await {
                Some(result) => Json(result).into_response(),
                None => StatusCode::ACCEPTED.into_response(),
            },
        );
    }
    let (device, sender) = state
        .mcp_streams
        .sender(user_id, &query.sessionid)
        .await
        .ok_or_else(|| ApiError::not_found("MCP 会话不存在。"))?;
    if !query.device.is_empty() && query.device != device {
        return Ok(StatusCode::FORBIDDEN.into_response());
    }
    let sid = query.sessionid;
    let notification = body.get("id").is_none()
        && body["jsonrpc"] == "2.0"
        && body["method"].as_str().is_some_and(|s| !s.is_empty());
    let request = crate::integrations::handle_scoped_mcp(&state, user_id, body, &device, &sid);
    if notification {
        // Cancellation must still work when all response slots are occupied.
        let _ = request.await;
        return Ok(StatusCode::ACCEPTED.into_response());
    }
    if sender.is_closed() {
        return Ok(StatusCode::NOT_FOUND.into_response());
    }
    let permit = sender
        .clone()
        .try_reserve_owned()
        .map_err(|_| ApiError::service_unavailable("MCP 会话已断开或队列已满。"))?;
    // Legacy SSE clients expect 202 immediately, including while awaiting an approval.
    tokio::spawn(async move {
        if state.mcp_streams.sender(user_id, &sid).await.is_none() {
            return;
        }
        let reply = tokio::select! {
            _=sender.closed()=>return,
            result=request=>result,
        };
        if let Some(result) = reply {
            if state.mcp_streams.sender(user_id, &sid).await.is_some() {
                permit.send(result.to_string());
            }
        }
    });
    Ok(StatusCode::ACCEPTED.into_response())
}

/// 接收节点凭一次性截图上传票据提交的 JPEG 附件（`POST /api/upload`，对齐 Go `uploadScreenshot` + `SaveScreenshot`）。
async fn post_agent_upload(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let ct = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if ct != "image/jpeg" {
        return Err(ApiError::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "仅接受 JPEG 截图。",
        ));
    }
    let task_id = headers
        .get("x-ghosthand-task")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim()
        .to_owned();
    let upload_id = headers
        .get("x-ghosthand-upload")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim()
        .to_owned();
    let Some(ticket_raw) = extract_bearer_token(&headers) else {
        return Err(ApiError::unauthorized("截图上传票据无效或已使用。"));
    };
    if task_id.is_empty() || (!upload_id.is_empty() && upload_id.len() != 26) {
        return Err(ApiError::unauthorized("截图上传票据无效或已使用。"));
    }
    let ticket_digest =
        token_hash(ticket_raw).map_err(|_| ApiError::unauthorized("截图上传票据无效或已使用。"))?;

    if body.is_empty() || body.len() > gh_protocol::MAX_SCREENSHOT_SIZE {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "截图大小无效或超过 2 MiB 限制。",
        ));
    }
    if !body.starts_with(&[0xff, 0xd8, 0xff]) {
        return Err(ApiError::bad_request("截图格式或尺寸无效。"));
    }

    // A consumed ticket can only prove the identity of the original receipt.
    // It can no longer authorize a write, including after the task has ended.
    let lookup = {
        let task = task_id.clone();
        let upload = upload_id.clone();
        let digest = ticket_digest.clone();
        move |conn: &rusqlite::Connection| {
            conn.query_row(
                "SELECT a.id,a.size,a.sha256 FROM screenshot_tickets x
                 JOIN tasks t ON t.id=x.task_id
                 JOIN device_credentials c ON c.device_id=t.device_id
                 LEFT JOIN attachments a ON a.task_id=x.task_id AND a.upload_id=x.upload_id
                 WHERE x.task_id=?1 AND x.upload_id=?2 AND c.revoked_at IS NULL
                   AND x.expires_at>?4 AND t.expires_at>?4 AND (
                     (a.id IS NULL AND x.token_hash=?3 AND t.state IN ('running','paused')) OR
                     (a.id IS NOT NULL AND x.token_hash='used:'||?3 AND t.state IN ('running','paused','succeeded'))
                   )",
                params![task, upload, digest, now_unix_ms()],
                |r| {
                    let id = r.get::<_,Option<String>>(0)?;
                    match id {
                        Some(id) => Ok(Some((id, r.get::<_, i64>(1)?, r.get::<_, String>(2)?))),
                        None => Ok(None),
                    }
                },
            ).optional()
        }
    };
    let invalid = || ApiError::unauthorized("截图上传票据无效或已过期。");
    let body_digest = sha256_hex(&body);
    let receipt = |(id, size, digest): (String, i64, String)| {
        if digest != body_digest || size != body.len() as i64 {
            return Err(ApiError::new(StatusCode::CONFLICT, "upload_id 已绑定不同的截图内容。"));
        }
        Ok((StatusCode::OK, Json(json!({
            "attachment_id": id, "id": id, "size": size, "sha256": digest, "idempotent": true
        }))))
    };
    if let Some(existing) = state.stores.main.read(lookup.clone()).await?.ok_or_else(invalid)? {
        return receipt(existing);
    }

    let config = crate::integrations::read_system_settings(&state.stores.main, &state.cipher)
        .await?
        .webdav;
    let image = attachments::store(&state, &config, None, body.to_vec())
        .await
        .map_err(ApiError::bad_request)?;
    let stored = image.clone();
    let committed = state
        .stores
        .main
        .write(move |tx| {
            let now_tx = now_unix_ms();
            let claimed = tx.execute(
                "UPDATE screenshot_tickets SET token_hash='used:'||token_hash
                 WHERE task_id = ?1 AND upload_id = ?2 AND token_hash = ?3 AND expires_at > ?4
                   AND EXISTS(
                       SELECT 1 FROM tasks t
                       JOIN device_credentials c ON c.device_id = t.device_id
                       WHERE t.id = ?1 AND c.revoked_at IS NULL AND t.expires_at>?4 AND t.state IN ('running', 'paused')
                         AND ((t.source='quick' AND t.capability='screen.capture') OR
                            (t.source IN ('brain','mcp') AND EXISTS(SELECT 1 FROM brain_calls b
                               WHERE b.task_id=t.id AND b.id=?2 AND b.tool IN (?5,?6) AND b.result_json IS NULL)))
                   )",
                params![task_id, upload_id, ticket_digest, now_tx, gh_protocol::TOOL_OBSERVE,gh_protocol::TOOL_BROWSER_ACT],
            )?;
            if claimed == 0 {
                return Ok(false);
            }
            stored.insert(tx, &task_id, &upload_id)?;
            Ok(true)
        })
        .await;

    match committed {
        Ok(true) => Ok((
            StatusCode::CREATED,
            Json(json!({
                "attachment_id":image.id(),"id":image.id(),"size":image.size,"sha256":image.digest
            })),
        )),
        result => {
            attachments::rollback(&state, &[image]).await;
            result?;
            // Another valid request may have committed while this body was staged.
            let existing = state.stores.main.read(lookup).await?.flatten().ok_or_else(invalid)?;
            receipt(existing)
        }
    }
}

/// 读取已持久化附件原始字节（`GET /api/attachments/:id/content`）。
async fn get_attachment_content(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Response, ApiError> {
    serve_attachment_file(&state, &id, false).await
}

/// 读取已持久化附件缩略图（`GET /api/attachments/:id/thumb`）。
async fn get_attachment_thumb(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Response, ApiError> {
    serve_attachment_file(&state, &id, true).await
}

/// 根据附件 ID 从数据库与本地目录安全读取原图或缩略图。
async fn serve_attachment_file(
    state: &AppState,
    att_id: &str,
    thumb: bool,
) -> Result<Response, ApiError> {
    validate_safe_filename(att_id)?;
    if let Some(bytes) = attachments::read(state, att_id, thumb)
        .await
        .map_err(ApiError::not_found)?
    {
        return build_binary_response(bytes, "image/jpeg", false);
    }

    // 兼容用户聊天图片附件（以 `{att_id}.bin` 存于本地附件目录，不依赖 tasks 外键）。
    let fallback = state
        .config
        .data_dir
        .join("attachments")
        .join(format!("{att_id}.bin"));
    let bytes = fs::read(&fallback).map_err(|_| ApiError::not_found("附件不存在。"))?;
    let mime = sniff_attachment_mime(&bytes);
    build_binary_response(bytes, mime, false)
}

/// 根据文件头魔数推断聊天上传附件的 MIME 类型。
fn sniff_attachment_mime(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        "image/jpeg"
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        "image/gif"
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else {
        "application/octet-stream"
    }
}

/// 将 `InstallError` 映射为规范 HTTP 状态码（413 / 400 / 404 / 500）。
fn map_install_error(err: crate::agents::InstallError) -> ApiError {
    match err {
        crate::agents::InstallError::PayloadTooLarge => {
            ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, err.to_string())
        }
        crate::agents::InstallError::UnknownFile(_)
        | crate::agents::InstallError::InvalidFormat(_) => ApiError::bad_request(err.to_string()),
        crate::agents::InstallError::NotFound => ApiError::not_found(err.to_string()),
        crate::agents::InstallError::RangeNotSatisfiable(_) => {
            ApiError::new(StatusCode::RANGE_NOT_SATISFIABLE, err.to_string())
        }
        crate::agents::InstallError::Io(io) => ApiError::internal(io.to_string()),
    }
}

/// 筛选某平台目录中已实际上传的安装包条目，按 Go v1 契约返回 JSON 数组。
fn uploaded_platform_files(
    platform: crate::agents::InstallPlatform,
    dir: &std::path::Path,
) -> Json<Value> {
    let (files, _) = crate::agents::build_platform_manifest(platform, dir);
    let uploaded: Vec<_> = files.into_iter().filter(|entry| entry.present).collect();
    Json(serde_json::to_value(uploaded).unwrap_or_else(|_| json!([])))
}

/// 列出 Windows 配对安装包文件清单。
async fn get_pairing_windows_files(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
) -> Json<Value> {
    uploaded_platform_files(
        crate::agents::InstallPlatform::Windows,
        &state.agent_keys.windows_install_dir(),
    )
}

/// 上传 Windows 配对安装包文件（校验 AMD64 PE32+ 格式并返回 201 Created）。
async fn post_pairing_windows_file(
    RecentSession(_): RecentSession,
    State(state): State<AppState>,
    AxumPath(name): AxumPath<String>,
    body: Bytes,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let entry = crate::agents::save_platform_installer_file(
        crate::agents::InstallPlatform::Windows,
        &state.agent_keys.windows_install_dir(),
        &name,
        &body,
    )
    .map_err(map_install_error)?;
    Ok((
        StatusCode::CREATED,
        Json(serde_json::to_value(entry).unwrap_or_default()),
    ))
}

/// 列出 Linux 配对安装包文件清单。
async fn get_pairing_linux_files(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
) -> Json<Value> {
    uploaded_platform_files(
        crate::agents::InstallPlatform::Linux,
        &state.agent_keys.linux_install_dir(),
    )
}

/// 上传 Linux 配对安装包文件（校验 64 位 ELF 格式并返回 201 Created）。
async fn post_pairing_linux_file(
    RecentSession(_): RecentSession,
    State(state): State<AppState>,
    AxumPath(name): AxumPath<String>,
    body: Bytes,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let entry = crate::agents::save_platform_installer_file(
        crate::agents::InstallPlatform::Linux,
        &state.agent_keys.linux_install_dir(),
        &name,
        &body,
    )
    .map_err(map_install_error)?;
    Ok((
        StatusCode::CREATED,
        Json(serde_json::to_value(entry).unwrap_or_default()),
    ))
}

/// 列出 Android 配对安装包文件清单。
async fn get_pairing_android_files(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
) -> Json<Value> {
    uploaded_platform_files(
        crate::agents::InstallPlatform::Android,
        &state.agent_keys.android_install_dir(),
    )
}

/// 上传 Android 配对安装包文件（区分 ARM64 ELF、APK 与模块 ZIP，返回 201 Created）。
async fn post_pairing_android_file(
    RecentSession(_): RecentSession,
    State(state): State<AppState>,
    AxumPath(name): AxumPath<String>,
    body: Bytes,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let entry = crate::agents::save_platform_installer_file(
        crate::agents::InstallPlatform::Android,
        &state.agent_keys.android_install_dir(),
        &name,
        &body,
    )
    .map_err(map_install_error)?;
    Ok((
        StatusCode::CREATED,
        Json(serde_json::to_value(entry).unwrap_or_default()),
    ))
}

/// 下载 Android 配对包文件（支持合法管理员会话或安全来源下的节点密钥 Bearer 鉴权，显式无效凭据直接拒绝）。
async fn get_pairing_android_download(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(name): AxumPath<String>,
) -> Result<Response, ApiError> {
    if let Some(bearer) = extract_bearer_token(&headers) {
        if !is_install_origin_allowed(&headers, state.config.secure_origin) {
            return Err(ApiError::forbidden("请通过 HTTPS 下载 Android 安装包。"));
        }
        let valid_raw = state.agent_keys.verify_node_key(bearer);
        let valid_b64 = state.agent_keys.verify_install_bearer_key(bearer);
        if !valid_raw && !valid_b64 {
            return Err(ApiError::unauthorized("节点接入密钥无效。"));
        }
    } else {
        let secure = crate::auth::is_https_request(&headers, state.config.secure_origin);
        let token = crate::auth::extract_session_cookie(&headers, secure)
            .ok_or_else(|| ApiError::unauthorized("请先登录或提供有效节点接入密钥。"))?;
        state.auth.verify_session(&token).await?;
    }
    crate::agents::serve_installer_file(
        crate::agents::InstallPlatform::Android,
        &state.agent_keys.android_install_dir(),
        &name,
        &headers,
    )
    .await
    .map_err(map_install_error)
}

/// 返回编译期嵌入的 Windows PowerShell 在线安装引导脚本（强制 HTTPS 或本机回环源，不拼接不可信请求头）。
async fn get_windows_install_ps1(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if !is_install_origin_allowed(&headers, state.config.secure_origin) {
        return Err(ApiError::forbidden("请通过 HTTPS 下载 Windows 安装脚本。"));
    }
    build_binary_response(
        crate::agents::WINDOWS_INSTALL_PS1_TEMPLATE
            .as_bytes()
            .to_vec(),
        "text/plain; charset=utf-8",
        false,
    )
}

/// 返回 Windows 安装文件清单与 SHA-256 摘要（缺必选件返回 409 Conflict，对齐 `install_windows.ps1`）。
async fn get_windows_install_manifest(
    InstallKeyAuth: InstallKeyAuth,
    State(state): State<AppState>,
) -> Result<Json<Value>, ApiError> {
    let (files, complete) = crate::agents::build_platform_manifest(
        crate::agents::InstallPlatform::Windows,
        &state.agent_keys.windows_install_dir(),
    );
    if !complete {
        return Err(ApiError::conflict("Windows 必选安装包尚未全部上传完成。"));
    }
    Ok(Json(serde_json::to_value(files).unwrap_or_default()))
}

/// 下载 Windows 安装文件（Range 异步流式分发，隔离于 `windows-install` 目录）。
async fn get_windows_install_file(
    InstallKeyAuth: InstallKeyAuth,
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(name): AxumPath<String>,
) -> Result<Response, ApiError> {
    crate::agents::serve_installer_file(
        crate::agents::InstallPlatform::Windows,
        &state.agent_keys.windows_install_dir(),
        &name,
        &headers,
    )
    .await
    .map_err(map_install_error)
}

/// 返回编译期嵌入的 Linux Shell 在线安装引导脚本（强制 HTTPS 或本机回环源，不拼接不可信请求头）。
async fn get_linux_install_sh(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if !is_install_origin_allowed(&headers, state.config.secure_origin) {
        return Err(ApiError::forbidden("请通过 HTTPS 下载 Linux 安装脚本。"));
    }
    build_binary_response(
        crate::agents::LINUX_INSTALL_SH_TEMPLATE.as_bytes().to_vec(),
        "text/x-shellscript; charset=utf-8",
        false,
    )
}

/// 返回 Linux 安装文件清单与 SHA-256 摘要（缺必选件返回 409 Conflict，对齐 `install_linux.sh`）。
async fn get_linux_install_manifest(
    InstallKeyAuth: InstallKeyAuth,
    State(state): State<AppState>,
) -> Result<Json<Value>, ApiError> {
    let (files, complete) = crate::agents::build_platform_manifest(
        crate::agents::InstallPlatform::Linux,
        &state.agent_keys.linux_install_dir(),
    );
    if !complete {
        return Err(ApiError::conflict("Linux 安装包 ghosthand-core 尚未上传。"));
    }
    Ok(Json(serde_json::to_value(files).unwrap_or_default()))
}

/// 下载 Linux 安装文件（Range 异步流式分发，隔离于 `linux-install` 目录）。
async fn get_linux_install_file(
    InstallKeyAuth: InstallKeyAuth,
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(name): AxumPath<String>,
) -> Result<Response, ApiError> {
    crate::agents::serve_installer_file(
        crate::agents::InstallPlatform::Linux,
        &state.agent_keys.linux_install_dir(),
        &name,
        &headers,
    )
    .await
    .map_err(map_install_error)
}

/// 处理交互终端 WebSocket 入口：校验会话、Shell 与设备在线/终端能力，并与在线 Agent 建立双向终端转发。
async fn get_device_terminal_ws(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    AxumPath(device): AxumPath<String>,
    Query(query): Query<TerminalWsQuery>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    if device == "__chat__" {
        return Err(ApiError::conflict("此设备不支持远程终端。"));
    }
    let Some(shell) = parse_terminal_shell(&query.shell) else {
        return Err(ApiError::bad_request("终端类型或尺寸无效。"));
    };
    if query.cols < 1 || query.rows < 1 {
        return Err(ApiError::bad_request("终端类型或尺寸无效。"));
    }
    let (cols, rows) = gh_protocol::clamp_terminal_dimensions(query.cols, query.rows);

    let dev_check = device.clone();
    let dev_meta: Option<(String, i64, bool)> = state
        .stores
        .main
        .read(move |conn| {
            conn.query_row(
                "SELECT d.platform, d.is_demo,
                        EXISTS(SELECT 1 FROM device_credentials c WHERE c.device_id = d.id AND c.revoked_at IS NOT NULL)
                 FROM devices d WHERE d.id = ?1",
                params![dev_check],
                |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? != 0)),
            )
            .optional()
        })
        .await?;
    let Some((platform, is_demo, revoked)) = dev_meta else {
        return Err(ApiError::not_found("设备不存在。"));
    };
    if revoked || is_demo != 0 || !matches!(platform.as_str(), "windows" | "linux" | "android") {
        return Err(ApiError::conflict("此设备不支持远程终端。"));
    }

    if let Some(peer) = state.hub.get_peer(&device) {
        let session_id = new_id();
        let events_rx = peer
            .register_terminal(session_id.clone(), "", 0)
            .map_err(|reason| {
                if reason == "busy" {
                    ApiError::new(StatusCode::TOO_MANY_REQUESTS, "设备已达到终端会话上限。")
                } else {
                    ApiError::conflict("此设备不支持远程终端。")
                }
            })?;

        let token = session.token;
        let st = state.clone();
        return Ok(ws
            .max_frame_size(gh_protocol::MAX_TERMINAL_FRAME_SIZE)
            .max_message_size(gh_protocol::MAX_TERMINAL_FRAME_SIZE)
            .on_upgrade(move |socket| {
                relay_terminal_websocket(
                    socket, st, peer, session_id, events_rx, shell, cols, rows, token,
                )
            }));
    }

    // 兼容 SSH 受管设备（直连或宿主节点中转）的交互式 Web 终端入口。
    let Some(ssh_rec) = state.ssh_sessions.get(&device) else {
        return Err(ApiError::conflict("设备离线。"));
    };
    if ssh_rec.phase != gh_protocol::SshSessionPhase::Ready || ssh_rec.host_key_fp.is_empty() {
        return Err(ApiError::conflict("SSH 会话尚未就绪或未通过主机指纹核验。"));
    }
    let token = session.token;
    let st = state.clone();
    match ssh_rec.mode {
        crate::fleet::SshTransportMode::HostAgent {
            host_agent_id,
            host_conn_gen,
            ..
        } => {
            let Some(host_peer) = state
                .hub
                .get_peer(&host_agent_id)
                .filter(|p| p.conn_gen == host_conn_gen)
            else {
                return Err(ApiError::conflict("目标 SSH 设备的托管宿主节点当前离线。"));
            };
            let session_id = new_id();
            let events_rx = host_peer
                .register_terminal(session_id.clone(), &device, ssh_rec.generation)
                .map_err(|reason| {
                    if reason == "busy" {
                        ApiError::new(StatusCode::TOO_MANY_REQUESTS, "宿主节点已达到终端会话上限。")
                    } else {
                        ApiError::conflict("托管宿主节点不支持远程终端。")
                    }
                })?;
            let target_id = device.clone();
            let generation = ssh_rec.generation;
            Ok(ws
                .max_frame_size(gh_protocol::MAX_TERMINAL_FRAME_SIZE)
                .max_message_size(gh_protocol::MAX_TERMINAL_FRAME_SIZE)
                .on_upgrade(move |socket| {
                    relay_terminal_websocket_for(
                        socket, st, host_peer, session_id, events_rx, shell, cols, rows, token,
                        target_id, generation,
                    )
                }))
        }
        crate::fleet::SshTransportMode::Direct => {
            let target_id = device.clone();
            let generation = ssh_rec.generation;
            Ok(ws
                .max_frame_size(gh_protocol::MAX_TERMINAL_FRAME_SIZE)
                .max_message_size(gh_protocol::MAX_TERMINAL_FRAME_SIZE)
                .on_upgrade(move |socket| async move {
                    // Dropping the terminal future also kills its OpenSSH child, even
                    // when the browser is blocked and cannot drain terminal output.
                    tokio::select! {
                        biased;
                        _ = ssh_rec.cancelled.cancelled() => {}
                        _ = relay_direct_ssh_terminal_websocket(
                            socket, st, target_id, generation, cols, rows, token,
                        ) => {}
                    }
                }))
        }
    }
}

async fn check_windows_peer(state:&AppState,device:&str,generation:u64,require_unlocked:bool)->Result<(),ApiError>{
    let id=device.to_owned();
    let allowed=state.stores.main.read(move|db|db.query_row(
        "SELECT EXISTS(SELECT 1 FROM devices d JOIN device_credentials c ON c.device_id=d.id
        WHERE d.id=?1 AND d.platform='windows' AND d.is_demo=0 AND c.revoked_at IS NULL
        AND d.conn_gen=?2 AND d.conn_state IN ('online','unstable') AND d.helper_state='ready'
        AND (NOT ?3 OR d.desktop_state='unlocked'))",params![id,generation,require_unlocked],|r|r.get::<_,bool>(0)
    )).await?;
    if !allowed || !state.hub.get_peer(device).is_some_and(|p|p.conn_gen==generation && p.browser_supported) {
        return Err(ApiError::conflict("设备连接已变更、Helper 未就绪或桌面状态不符合要求。"));
    }
    Ok(())
}

async fn browser_status(
    state: &AppState,
    device: &str,
    browser:&str,
    generation:u64,
) -> Result<gh_protocol::BrowserExtensionStatus, ApiError> {
    let offline = || ApiError::conflict("设备已离线或连接已变更。");
    check_windows_peer(state,device,generation,false).await?;
    let peer = state.hub.get_peer(device).filter(|p|p.conn_gen==generation).ok_or_else(offline)?;
    let req = gh_protocol::DesktopRequest {
        operation_id: new_id(),
        ticket: String::new(),
        port: 0,
        session_id: 0,
        expires_at: now_unix_ms() + 10000,
    };
    let (_slot,rx)=peer.desktop_queries.register(generation,&req.operation_id,MessageType::BrowserExtStatus)
        .ok_or_else(||ApiError::conflict("正在查询扩展状态，请稍后刷新。"))?;
    let req=gh_protocol::BrowserStatusRequest{request:req,browser:if browser=="chrome" {String::new()}else{browser.into()}};
    let reply = tokio::time::timeout(Duration::from_secs(10), async {
        peer.send_zero_seq(MessageType::BrowserExtStatus, &req)
            .await
            .map_err(|_| offline())?;
        rx.await.map_err(|_| offline())
    })
    .await;
    let result =
        reply.map_err(|_| ApiError::new(StatusCode::GATEWAY_TIMEOUT, "读取扩展状态超时。"))??;
    check_windows_peer(state,device,generation,false).await?;
    if now_unix_ms()>=req.request.expires_at || result.code.is_some(){return Err(offline());}
    result
        .detail
        .filter(|raw| result.ok && raw.get().len() <= 8192)
        .and_then(|raw| serde_json::from_str::<gh_protocol::BrowserExtensionStatus>(raw.get()).ok())
        .filter(|s| s.valid_for(browser))
        .ok_or_else(|| ApiError::new(StatusCode::BAD_GATEWAY, "节点无法读取目标浏览器扩展状态。"))
}

async fn get_browser_extension(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    AxumPath(device): AxumPath<String>,
    Query(query): Query<std::collections::BTreeMap<String, String>>,
) -> Result<Json<gh_protocol::BrowserExtensionStatus>, ApiError> {
    let browser=match query.get("browser").map(String::as_str){
        None|Some(""|"chrome")=>"chrome",
        Some("edge"|"msedge")=>"edge",
        _=>return Err(ApiError::bad_request("仅支持 Chrome 和 Edge。")),
    };
    let generation=state.hub.get_peer(&device).ok_or_else(||ApiError::conflict("设备已离线。"))?.conn_gen;
    Ok(Json(browser_status(&state,&device,browser,generation).await?))
}

async fn post_browser_extension(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    AxumPath(device): AxumPath<String>,
    Json(input): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let action = input["action"].as_str().unwrap_or_default();
    if input["browser"] != "chrome" || !matches!(action, "install" | "uninstall") {
        return Err(ApiError::bad_request(
            "请选择 Chrome 插件的安装或卸载操作。",
        ));
    }
    let generation=state.hub.get_peer(&device).ok_or_else(||ApiError::conflict("设备已离线。"))?.conn_gen;
    let status = browser_status(&state, &device,"chrome",generation).await?;
    let skipped_message = match action {
        "install" if status.connected || status.installed => {
            Some("该设备已安装 GhostHand Chrome 插件，无需重复安装。")
        }
        "uninstall"
            if !(status.connected
                || status.installed
                || status.registered
                || status.bundle_present) =>
        {
            Some("该设备未安装 Chrome 插件，无需卸载。")
        }
        _ => None,
    };
    if let Some(message) = skipped_message {
        let mut reply = json!(status);
        reply["skipped"] = json!(true);
        reply["message"] = json!(message);
        return Ok(Json(reply));
    }

    check_windows_peer(&state,&device,generation,true).await?;
    let res = crate::integrations::mcp::dispatch_device_mcp_tool(
        &state,
        session.user_id,
        &device,
        generation,
        gh_protocol::TOOL_BROWSER_EXT_MANAGE,
        json!({ "action": action, "browser": "chrome" }),
        true,
        // Go `CallBrowserExtension` quiet TTL：toolTimeout+10。
        gh_protocol::tool_timeout_secs(gh_protocol::TOOL_BROWSER_EXT_MANAGE, b"{}") + 10,
    )
    .await;
    let verified=match res {
        Err(_)=>Err(ApiError::new(StatusCode::BAD_GATEWAY,"浏览器扩展管理请求失败。")),
        Ok(_)=>browser_status(&state,&device,"chrome",generation).await.and_then(|status|{
            let done=if action=="install"{status.connected||status.installed}
                else{!(status.connected||status.installed||status.registered||status.bundle_present)};
            if done {Ok(status)} else {Err(ApiError::conflict("扩展状态尚未达到预期，无法确认操作成功。"))}
        }),
    };
    let success=verified.is_ok();
    let now = now_unix_ms();
    let dev_audit = device.clone();
    let act_audit = action.to_owned();
    state
        .stores
        .main
        .write(move |tx| {
            tx.execute(
                "INSERT INTO audit_logs(user_id, device_id, action, detail_json, created_at)
                 VALUES (?1, ?2, 'browser.ext_manage', ?3, ?4)",
                params![
                    session.user_id,
                    dev_audit,
                    json!({ "browser": "chrome", "action": act_audit,"verified":success }).to_string(),
                    now
                ],
            )?;
            crate::workbench::events::record_change_in_tx(tx, &dev_audit)?;
            Ok(())
        })
        .await?;
    state.events.device_changed(device.clone());
    let mut reply=json!(verified?);
    reply["skipped"]=json!(false);
    reply["detail"]=json!({"verified":true});
    reply["message"] = json!(if action == "install" {
        "已确认 Chrome 扩展安装状态。"
    } else {
        "已确认 Chrome 扩展卸载状态。"
    });
    Ok(Json(reply))
}

/// 读取设备 RDP 配置状态（`device_rdp_credentials`）及最近一次缓存的预检报告。
async fn get_device_rdp(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    AxumPath(device): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let preflight = state.rdp_ops.get_preflight(&device);
    let dev = device.clone();
    let row: Option<DeviceRdpStatusResponse> = state
        .stores
        .main
        .read(move |conn| {
            conn.query_row(
                "SELECT username, domain, rdp_port, auto_unlock, auto_relock,
                        keep_system_awake, auth_fail_count, suspended, last_result
                 FROM device_rdp_credentials WHERE device_id = ?1",
                params![dev],
                |r| {
                    Ok(DeviceRdpStatusResponse {
                        configured: true,
                        username: r.get(0)?,
                        domain: r.get(1)?,
                        rdp_port: r.get::<_, i64>(2)? as u16,
                        auto_unlock: r.get::<_, i64>(3)? != 0,
                        auto_relock: r.get::<_, i64>(4)? != 0,
                        keep_system_awake: r.get::<_, i64>(5)? != 0,
                        auth_fail_count: r.get(6)?,
                        suspended: r.get::<_, i64>(7)? != 0,
                        last_result: r.get(8)?,
                        preflight: None,
                    })
                },
            )
            .optional()
        })
        .await?;
    let mut dto = row.unwrap_or(DeviceRdpStatusResponse {
        configured: false,
        username: String::new(),
        domain: String::new(),
        rdp_port: 3389,
        auto_unlock: true,
        auto_relock: true,
        keep_system_awake: false,
        auth_fail_count: 0,
        suspended: false,
        last_result: String::new(),
        preflight: None,
    });
    dto.preflight = preflight;
    Ok(Json(serde_json::to_value(dto).unwrap_or_default()))
}

/// 保存设备 RDP 凭据与解锁策略（校验安全来源、改密清零失败锁定、同步下发 `desktop_policy`）。
async fn post_device_rdp_config(
    RecentSession(session): RecentSession,
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(device): AxumPath<String>,
    Json(input): Json<UpdateRdpConfigRequest>,
) -> Result<StatusCode, ApiError> {
    if !is_install_origin_allowed(&headers, state.config.secure_origin) {
        return Err(ApiError::forbidden("保存 RDP 凭据需通过 HTTPS 或本机回环访问。"));
    }
    let username = input.username.trim().to_owned();
    if username.is_empty() || input.rdp_port == 0 {
        return Err(ApiError::bad_request("RDP 用户名与端口不能为空。"));
    }
    let aad = format!("device-rdp-v1:{device}");
    let sealed = state
        .cipher
        .seal(aad.as_bytes(), input.password.as_bytes())
        .map_err(|_| ApiError::internal("RDP 凭据加密失败。"))?;
    let domain = input.domain.trim().to_owned();
    let keep_awake = input.keep_system_awake;
    let password_changed = !input.password.is_empty();
    let dev_db = device.clone();
    let now = now_unix_ms();
    state
        .stores
        .main
        .write(move |tx| {
            tx.execute(
                "INSERT INTO device_rdp_credentials(
                    device_id, username, domain, password_sealed, rdp_port,
                    auto_unlock, auto_relock, keep_system_awake, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(device_id) DO UPDATE SET
                    username = excluded.username,
                    domain = excluded.domain,
                    password_sealed = CASE WHEN ?10 = 1 THEN excluded.password_sealed ELSE password_sealed END,
                    auth_fail_count = CASE WHEN ?10 = 1 THEN 0 ELSE auth_fail_count END,
                    suspended = CASE WHEN ?10 = 1 THEN 0 ELSE suspended END,
                    rdp_port = excluded.rdp_port,
                    auto_unlock = excluded.auto_unlock,
                    auto_relock = excluded.auto_relock,
                    keep_system_awake = excluded.keep_system_awake,
                    updated_at = MAX(device_rdp_credentials.updated_at+1,excluded.updated_at)",
                params![
                    dev_db,
                    username,
                    domain,
                    sealed,
                    input.rdp_port as i64,
                    input.auto_unlock as i64,
                    input.auto_relock as i64,
                    keep_awake as i64,
                    now,
                    password_changed as i64,
                ],
            )?;
            tx.execute(
                "INSERT INTO audit_logs(user_id, device_id, action, detail_json, created_at)
                 VALUES (?1, ?2, 'rdp.config', ?3, ?4)",
                params![
                    session.user_id,
                    dev_db,
                    json!({ "keep_system_awake": keep_awake, "password_updated": password_changed })
                        .to_string(),
                    now
                ],
            )?;
            crate::workbench::events::record_change_in_tx(tx, &dev_db)?;
            Ok(())
        })
        .await?;

    if let Some(peer) = state.hub.get_peer(&device) {
        let _ = peer
            .send_zero_seq(
                MessageType::ConfigUpdate,
                &json!({ "desktop_policy": { "keep_system_awake": keep_awake } }),
            )
            .await;
    }
    state.events.device_changed(device);
    Ok(StatusCode::NO_CONTENT)
}

/// 下发 RDP 预检指令并追踪节点真实执行回执。
async fn post_device_rdp_preflight(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    AxumPath(device): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let val =
        crate::agents::dispatch_rdp_operation(&state, &device, MessageType::RdpPreflight, session.user_id)
            .await?;
    Ok(Json(val))
}

/// 下发 RDP 解锁指令（签发一次性票据、追踪真实执行结果并在连续失败时锁定）。
async fn post_device_rdp_unlock(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    AxumPath(device): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let val =
        crate::agents::dispatch_rdp_operation(&state, &device, MessageType::RdpUnlock, session.user_id)
            .await?;
    Ok(Json(val))
}

/// 下发 RDP 锁屏指令并追踪节点执行回执。
async fn post_device_rdp_lock(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    AxumPath(device): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let val =
        crate::agents::dispatch_rdp_operation(&state, &device, MessageType::RdpLock, session.user_id)
            .await?;
    Ok(Json(val))
}

/// 节点凭设备身份与一次性票据换取 RDP 凭据（拒绝携带 Origin 的浏览器请求，强制原子消耗单次票据）。
async fn post_agent_rdp_credential(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(operation): AxumPath<String>,
) -> Result<Response, ApiError> {
    if headers.contains_key(header::ORIGIN)
        || !is_install_origin_allowed(&headers, state.config.secure_origin)
    {
        return Err(ApiError::forbidden("此接口仅接受节点的 HTTPS 请求。"));
    }
    let device_id = headers
        .get("x-ghosthand-device")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let device_token = headers
        .get("x-ghosthand-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    verify_agent_credentials(&state, device_id, device_token).await?;
    let Some(ticket_raw) = extract_bearer_token(&headers) else {
        return Err(ApiError::unauthorized("缺少一次性 RDP 凭据票据。"));
    };
    let cred =
        crate::agents::redeem_rdp_credential(&state, &operation, device_id, ticket_raw).await?;
    Ok(([(header::CACHE_CONTROL,"no-store")],Json(cred)).into_response())
}

/// 分发 FreeRDP 可选组件二进制（强制校验设备身份，且仅从 `windows-install` 隔离目录读取）。
/// 内嵌的 Windows FreeRDP 完整依赖归档（含 `wfreerdp.exe` 及全部运行时 DLL，对齐 Go `backend/internal/agents/FreeRDP.zip`）。
const EMBEDDED_FREERDP_ZIP: &[u8] = include_bytes!("../../assets/FreeRDP.zip");

async fn get_agent_freerdp_component(
    _agent: AgentAuth,
    State(state): State<AppState>,
) -> Result<Response, ApiError> {
    let custom_zip = state.agent_keys.windows_install_dir().join("FreeRDP.zip");
    let bytes = if custom_zip.is_file() {
        fs::read(&custom_zip).map_err(|_| ApiError::not_found("无法读取 FreeRDP.zip 组件。"))?
    } else {
        EMBEDDED_FREERDP_ZIP.to_vec()
    };
    let digest = gh_protocol::sha256_hex(&bytes);
    let mut resp = build_binary_response(bytes, "application/zip", true)?;
    resp.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment; filename=\"FreeRDP.zip\""),
    );
    if let Ok(val) = HeaderValue::from_str(&digest) {
        resp.headers_mut()
            .insert(header::HeaderName::from_static("x-ghosthand-sha256"), val);
    }
    Ok(resp)
}

/// 下载指定运维操作收集的诊断日志包（强制校验操作归属当前设备且已上传，防止跨设备越权读取）。
async fn get_device_operation_log(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    AxumPath((device, operation)): AxumPath<(String, String)>,
) -> Result<Response, ApiError> {
    validate_safe_filename(&operation)?;
    let dev = device.clone();
    let op = operation.clone();
    let owned: bool = state
        .stores
        .main
        .read(move |conn| {
            conn.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM device_operations
                    WHERE device_id = ?1 AND id = ?2 AND uploaded_at IS NOT NULL
                 )",
                params![dev, op],
                |r| r.get::<_, i64>(0),
            )
            .map(|v| v != 0)
        })
        .await?;
    if !owned {
        return Err(ApiError::not_found("日志文件不存在或尚未上传。"));
    }
    let path = state
        .agent_keys
        .logs_dir()
        .join(format!("{operation}.jsonl.gz"));
    let bytes = fs::read(path).map_err(|_| ApiError::not_found("日志文件不存在或尚未上传。"))?;
    build_binary_response(bytes, "application/gzip", true)
}

/// 下载已排队的旧版 Agent 发行包（强制校验设备身份与 `device_operations` 排队归属，且严格隔离于 `agents/packages/{id}.zip`）。
async fn get_agent_release_file(
    agent: AgentAuth,
    State(state): State<AppState>,
    AxumPath(release): AxumPath<String>,
) -> Result<Response, ApiError> {
    validate_safe_filename(&release)?;
    let dev = agent.device_id.clone();
    let rel = release.clone();
    let allowed: bool = state
        .stores
        .main
        .read(move |conn| {
            conn.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM device_operations
                    WHERE device_id = ?1 AND release_id = ?2 AND state = 'queued'
                 )",
                params![dev, rel],
                |r| r.get::<_, i64>(0),
            )
            .map(|v| v != 0)
        })
        .await?;
    if !allowed {
        return Err(ApiError::not_found("未找到当前设备待下发的发行包。"));
    }
    let path = state
        .agent_keys
        .packages_dir()
        .join(format!("{release}.zip"));
    let bytes = fs::read(path).map_err(|_| ApiError::not_found("发行包文件不存在。"))?;
    build_binary_response(bytes, "application/zip", true)
}

/// 下载 Core 热更新二进制包（强制校验 HTTPS/回环来源、设备身份及排队/近期更新记录，支持 HTTP Range 断点续传）。
async fn get_agent_core_update_file(
    agent: AgentAuth,
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(release): AxumPath<String>,
) -> Result<Response, ApiError> {
    if !is_install_origin_allowed(&headers, state.config.secure_origin) {
        return Err(ApiError::forbidden("请通过 HTTPS 下载 Core 升级文件。"));
    }
    validate_safe_filename(&release)?;
    let dev = agent.device_id.clone();
    let rel = release.clone();
    let resume_cutoff = now_unix_ms() - 1_500_000;
    let sha_opt: Option<String> = state
        .stores
        .main
        .read(move |conn| {
            conn.query_row(
                "SELECT r.sha256
                 FROM agent_releases r
                 JOIN device_operations o ON o.release_id = r.id
                 WHERE r.id = ?1 AND o.device_id = ?2
                   AND (
                       o.state = 'queued'
                       OR (o.state = 'unknown' AND o.created_at >= ?3)
                   )
                   AND (
                       (r.component = 'core-binary' AND o.kind = 'agent.update')
                       OR (r.component = 'android-apk' AND o.kind = 'android.apk_update')
                   )
                 ORDER BY o.created_at DESC
                 LIMIT 1",
                params![rel, dev, resume_cutoff],
                |r| r.get(0),
            )
            .optional()
        })
        .await?;
    let Some(digest) = sha_opt else {
        return Err(ApiError::not_found("未找到当前设备待执行的 Core 更新包。"));
    };
    if digest.len() != 64 || hex::decode(&digest).is_err() {
        return Err(ApiError::not_found("更新包校验摘要无效。"));
    }
    let path = state.agent_keys.core_updates_dir().join(&digest);
    let range_hdr = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    build_range_file_response(&path, range_hdr.as_deref(), "application/octet-stream", true)
}

/// 为节点日志收集操作签发 10 分钟一次性上传票据（强制校验设备身份与 `log.collect` 操作归属）。
async fn post_agent_log_ticket(
    agent: AgentAuth,
    State(state): State<AppState>,
    AxumPath(operation): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    validate_safe_filename(&operation)?;
    let ticket = gh_protocol::new_token();
    let hash = token_hash(&ticket).map_err(|e| ApiError::internal(e.to_string()))?;
    let exp = now_unix_ms() + 600_000;
    let op = operation.clone();
    let dev = agent.device_id.clone();
    let updated = state
        .stores
        .main
        .write(move |tx| {
            let n = tx.execute(
                "UPDATE device_operations
                 SET ticket_hash = ?1, ticket_expiry = ?2
                 WHERE id = ?3 AND device_id = ?4
                   AND kind = 'log.collect' AND state = 'queued' AND uploaded_at IS NULL",
                params![hash, exp, op, dev],
            )?;
            Ok(n)
        })
        .await?;
    if updated == 0 {
        return Err(ApiError::not_found("未找到可签发上传票据的日志收集操作。"));
    }
    Ok(Json(json!({
        "token": ticket,
        "ticket": ticket,
        "expires_at": exp
    })))
}

/// 接收节点凭一次性日志上传票据提交的诊断日志压缩包（校验 `Bearer <ticket>` 哈希与有效期并原子消耗票据）。
async fn post_agent_log_upload(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(operation): AxumPath<String>,
    body: Bytes,
) -> Result<StatusCode, ApiError> {
    validate_safe_filename(&operation)?;
    let Some(ticket_raw) = extract_bearer_token(&headers) else {
        return Err(ApiError::unauthorized("日志上传票据无效或已过期。"));
    };
    let ticket_digest =
        token_hash(ticket_raw).map_err(|_| ApiError::unauthorized("日志上传票据无效或已过期。"))?;
    if body.is_empty() || body.len() > gh_protocol::MAX_LOG_SIZE {
        return Err(ApiError::bad_request("日志大小无效或超过 8 MiB 限制。"));
    }

    let now = now_unix_ms();
    let op_check = operation.clone();
    let hash_check = ticket_digest.clone();
    let valid: bool = state
        .stores
        .main
        .read(move |conn| {
            conn.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM device_operations
                    WHERE id = ?1 AND ticket_hash = ?2 AND ticket_expiry > ?3
                      AND uploaded_at IS NULL AND state = 'queued' AND kind = 'log.collect'
                 )",
                params![op_check, hash_check, now],
                |r| r.get::<_, i64>(0),
            )
            .map(|v| v != 0)
        })
        .await?;
    if !valid {
        return Err(ApiError::unauthorized("日志上传票据无效或已过期。"));
    }

    let dir = state.agent_keys.logs_dir();
    fs::create_dir_all(&dir).map_err(|e| ApiError::internal(e.to_string()))?;
    let tmp_path = dir.join(format!(".{operation}.{}.tmp", new_id()));
    let final_path = dir.join(format!("{operation}.jsonl.gz"));
    fs::write(&tmp_path, &body).map_err(|e| ApiError::internal(e.to_string()))?;

    let op_db = operation.clone();
    let committed = state
        .stores
        .main
        .write(move |tx| {
            let now_tx = now_unix_ms();
            let n = tx.execute(
                "UPDATE device_operations
                 SET uploaded_at = ?1, ticket_hash = NULL, ticket_expiry = NULL
                 WHERE id = ?2 AND ticket_hash = ?3 AND ticket_expiry > ?1
                   AND uploaded_at IS NULL AND state = 'queued' AND kind = 'log.collect'",
                params![now_tx, op_db, ticket_digest],
            )?;
            Ok(n)
        })
        .await;

    match committed {
        Ok(n) if n > 0 => {
            if let Err(err) = fs::rename(&tmp_path, &final_path) {
                let _ = fs::remove_file(&tmp_path);
                return Err(ApiError::internal(err.to_string()));
            }
            Ok(StatusCode::NO_CONTENT)
        }
        Ok(_) => {
            let _ = fs::remove_file(&tmp_path);
            Err(ApiError::unauthorized("日志上传票据无效或已使用。"))
        }
        Err(err) => {
            let _ = fs::remove_file(&tmp_path);
            Err(ApiError::from(err))
        }
    }
}

/// 更新已存在 SSH 设备的连接参数（校验宿主节点归属、主机/端口变更清空旧指纹并写审计日志）。
async fn post_device_ssh_config(
    RecentSession(session): RecentSession,
    State(state): State<AppState>,
    AxumPath(device): AxumPath<String>,
    Json(input): Json<UpdateSshConfigRequest>,
) -> Result<StatusCode, ApiError> {
    let host = input.host.trim().to_owned();
    let username = input.username.trim().to_owned();
    if !crate::fleet::ssh::valid_ssh_destination(&host, &username) || input.port == 0 {
        return Err(ApiError::bad_request("SSH 主机、端口或用户名格式无效。"));
    }
    if input.auth_kind != "password" && input.auth_kind != "private_key" {
        return Err(ApiError::bad_request(
            "SSH 认证方式必须为 password 或 private_key。",
        ));
    }
    let _operation=state.ssh_sessions.lock_device(&device).await;
    let sealed_opt = if input.secret.is_empty() {
        None
    } else {
        let aad = format!("device-ssh-v1:{device}");
        Some(
            state
                .cipher
                .seal(aad.as_bytes(), input.secret.as_bytes())
                .map_err(|_| ApiError::internal("SSH 凭据加密失败。"))?,
        )
    };
    let host_agent = input.host_agent_id.trim().to_owned();
    let dev_db = device.clone();
    let now = now_unix_ms();
    let changed = state
        .stores
        .main
        .write_result(move |tx| -> Result<usize, ApiError> {
            if !host_agent.is_empty() {
                let valid_host: bool = tx
                    .query_row(
                        "SELECT EXISTS(
                            SELECT 1 FROM devices d
                            WHERE d.id = ?1 AND d.id <> '__chat__' AND d.is_demo = 0 AND d.platform IN ('windows','linux')
                              AND EXISTS(SELECT 1 FROM device_credentials c WHERE c.device_id=d.id AND c.revoked_at IS NULL)
                              AND NOT EXISTS(SELECT 1 FROM device_ssh_credentials s WHERE s.device_id = d.id)
                        )",
                        params![host_agent],
                        |r| r.get::<_, i64>(0),
                    )
                    .map_err(crate::db::DbError::Sqlite)?
                    != 0;
                if !valid_host {
                    return Err(ApiError::bad_request("指定的托管宿主节点不存在或不可用。"));
                }
            }
            if sealed_opt.is_none() && !tx.query_row("SELECT EXISTS(SELECT 1 FROM device_ssh_credentials WHERE device_id=?1
                AND host=?2 AND port=?3 AND username=?4 AND auth_kind=?5 AND COALESCE(host_agent_id,'')=?6)",
                params![dev_db,host,input.port,username,input.auth_kind,host_agent],|r|r.get::<_,bool>(0))
                .map_err(crate::db::DbError::Sqlite)?{
                return Err(ApiError::bad_request("SSH 目标、宿主或认证方式已变更，请重新提供凭据。"));
            }
            let n = tx
                .execute(
                    "UPDATE device_ssh_credentials
                     SET host_key_fp = CASE WHEN host <> ?1 OR port <> ?2 OR username <> ?3 THEN '' ELSE host_key_fp END,
                         enabled = 0, keep_connected=0,retry_at=0,retry_count=0,sftp_available=NULL,last_error = '',
                         host = ?1, port = ?2, username = ?3, auth_kind = ?4,
                         secret_ciphertext = COALESCE(?5, secret_ciphertext),
                         host_agent_id = ?6, updated_at = ?7
                     WHERE device_id = ?8",
                    params![
                        host,
                        input.port as i64,
                        username,
                        input.auth_kind,
                        sealed_opt,
                        if host_agent.is_empty() {
                            None
                        } else {
                            Some(host_agent)
                        },
                        now,
                        dev_db,
                    ],
                )
                .map_err(crate::db::DbError::Sqlite)?;
            if n > 0 {
                tx.execute("UPDATE devices SET conn_state='offline' WHERE id=?1", [&dev_db])
                    .map_err(crate::db::DbError::Sqlite)?;
                tx.execute(
                    "INSERT INTO audit_logs(user_id, device_id, action, detail_json, created_at)
                     VALUES (?1, ?2, 'ssh.config', ?3, ?4)",
                    params![
                        session.user_id,
                        dev_db,
                        json!({ "host": host, "port": input.port }).to_string(),
                        now
                    ],
                )
                .map_err(crate::db::DbError::Sqlite)?;
                crate::workbench::events::record_change_in_tx(tx, &dev_db)
                    .map_err(crate::db::DbError::Sqlite)?;
            }
            Ok(n)
        })
        .await??;
    if changed == 0 {
        return Err(ApiError::not_found("SSH 设备不存在。"));
    }
    crate::fleet::ssh_session::retire_ssh_transport(&state, &device).await;
    state.events.device_changed(device);
    Ok(StatusCode::NO_CONTENT)
}

/// 发起或重连 SSH 受管设备（直连完成 TCP/SSH-2.0 握手与主机指纹核验，或通过托管宿主节点代理建连）。
async fn post_device_ssh_reconnect(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    AxumPath(device): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    match crate::fleet::reconnect_ssh_device(&state, &device, session.user_id).await {
        Ok(outcome) => Ok(Json(serde_json::to_value(outcome).unwrap_or_default())),
        Err(crate::fleet::SshError::NotFound) => Err(ApiError::not_found("SSH 设备不存在。")),
        Err(crate::fleet::SshError::Invalid(msg)) => Err(ApiError::bad_request(msg)),
        Err(err) => Err(ApiError::internal(err.to_string())),
    }
}

/// 主动幂等断开 SSH 设备连接、清理活跃会话并记录审计日志。
async fn post_device_ssh_disconnect(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    AxumPath(device): AxumPath<String>,
) -> Result<StatusCode, ApiError> {
    let changed = crate::fleet::disconnect_ssh_session(&state, &device, session.user_id)
        .await
        .map_err(|_| ApiError::internal("断开 SSH 设备失败。"))?;
    if !changed {
        return Err(ApiError::not_found("SSH 设备不存在。"));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// 更新音源仓库中的名称、优先级、启用态或脚本正文。
async fn post_update_music_source(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(mut input): Json<UpdateMusicSourceRequest>,
) -> Result<Json<Value>, ApiError> {
    let now = now_unix_ms();
    if input.refetch_url {
        if input.script.is_some() {
            return Err(ApiError::bad_request("不能同时提交脚本和重新拉取。"));
        }
        let source = crate::music::get_music_source(&state.stores.main, &id)
            .await
            .map_err(super::router::map_music_source_err)?;
        input.script = Some(crate::music::verify::import(&source.import_url).await?);
    }
    if let Some(script) = &mut input.script {
        if script.starts_with('\u{feff}') { script.drain(..3); }
    }
    let verify = input.script.is_some() && input.auto_verify.unwrap_or(true);
    if input
        .priority
        .is_some_and(|n| !(-100000..=100000).contains(&n))
        || input
            .name
            .as_ref()
            .is_some_and(|s| s.trim().is_empty() || s.chars().count() > 128)
    {
        return Err(ApiError::bad_request("音源名称或优先级无效。"));
    }
    if let Some(script) = &input.script {
        if script.trim().is_empty() || script.len() > MAX_MUSIC_SCRIPT {
            return Err(ApiError::bad_request("音源脚本为空或超过大小限制。"));
        }
        if verify {
            crate::music::verify::check_peer(&state, &input.verify_device_id, script.len())?;
        }
    }
    let metadata = input
        .script
        .as_deref()
        .map(gh_js_host::parse_lx_header_metadata);
    let verify_device = input.verify_device_id;
    let item_id = id.clone();
    let new_sha = input.script.as_deref().map(|s| sha256_hex(s.as_bytes()));
    let new_size = input.script.as_deref().map(|s| s.len() as i64);
    let (n,devices) = state
        .stores
        .main
        .write(move |tx| {
            let devices = crate::music::sources::pin_bound_snapshots(tx,&id,false)?;
            let n = tx.execute(
                "UPDATE music_sources
                 SET name = COALESCE(?1, name),
                     priority = COALESCE(?2, priority),
                     enabled = COALESCE(?3, enabled),
                     verify_status = CASE WHEN ?5 IS NOT NULL AND ?5<>script_sha256 THEN 'pending' ELSE verify_status END,
                     verify_generation = CASE WHEN ?5 IS NOT NULL AND ?5<>script_sha256 THEN '' ELSE verify_generation END,
                     verify_summary = CASE WHEN ?5 IS NOT NULL AND ?5<>script_sha256 THEN '' ELSE verify_summary END,
                     verified_at = CASE WHEN ?5 IS NOT NULL AND ?5<>script_sha256 THEN NULL ELSE verified_at END,
                     verify_detail_json = CASE WHEN ?5 IS NOT NULL AND ?5<>script_sha256 THEN '{}' ELSE verify_detail_json END,
                     declared_caps_json = CASE WHEN ?5 IS NOT NULL AND ?5<>script_sha256 THEN '{}' ELSE declared_caps_json END,
                     script_content = COALESCE(?4, script_content),
                     script_sha256 = COALESCE(?5, script_sha256),
                     script_size = COALESCE(?6, script_size),
                     version=COALESCE(?9,version),author=COALESCE(?10,author),homepage=COALESCE(?11,homepage),
                     description=COALESCE(?12,description),updated_at = ?7
                 WHERE id = ?8",
                params![
                    input.name.map(|s| s.trim().to_owned()),
                    input.priority,
                    input.enabled.map(|b| b as i64),
                    input.script,
                    new_sha,
                    new_size,
                    now,
                    id,
                    metadata.as_ref().map(|m|&m.version),metadata.as_ref().map(|m|&m.author),
                    metadata.as_ref().map(|m|&m.homepage),metadata.as_ref().map(|m|&m.description),
                ],
            )?;
            Ok((n,devices))
        })
        .await?;
    if n == 0 {
        return Err(ApiError::not_found("音源不存在。"));
    }
    if verify {
        crate::music::verify::start(
            &state,
            &item_id,
            crate::music::verify::Options {
                device_id: verify_device,
                ..Default::default()
            },
        )
        .await?;
    }
    let source = crate::music::get_music_source(&state.stores.main, &item_id)
        .await
        .map_err(super::router::map_music_source_err)?;
    Ok(Json(json!({"source":source,"affected_devices":devices})))
}

async fn post_verify_music_source(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    let options = if body.is_empty() {
        Default::default()
    } else {
        serde_json::from_slice(&body).map_err(|_| ApiError::bad_request("验证参数无效。"))?
    };
    crate::music::verify::start(&state, &id, options).await?;
    Ok(Json(json!({"id":id,"verify_status":"running"})))
}

async fn post_delete_music_source(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    #[derive(serde::Deserialize, Default)]
    struct DeleteOptions {
        #[serde(default)]
        sync_affected_devices: bool,
    }
    let options: DeleteOptions = if body.is_empty() { Default::default() } else {
        serde_json::from_slice(&body).map_err(|_|ApiError::bad_request("删除选项无效。"))?
    };
    let sync = options.sync_affected_devices;
    let (n, devices) = state.stores.main.write(move |tx| {
        let devices = crate::music::sources::pin_bound_snapshots(tx,&id,sync)?;
        let n = tx.execute("DELETE FROM music_sources WHERE id=?1", [id])?;
        Ok((n,devices))
    }).await?;
    if n==0 { return Err(ApiError::not_found("音源不存在。")); }
    if sync { deliver_music_bundles(&state,&devices).await; }
    Ok(Json(json!({"affected_devices":devices})))
}

async fn deliver_music_bundles(state:&AppState, devices:&[String]) -> usize {
    use futures_util::StreamExt;
    stream::iter(devices.to_vec()).map(|device| async move {
        let pushed = match push_music_bundle_to_device(state,&device).await {
            Ok(pushed) => pushed,
            Err(err) => {
                tracing::warn!(device, error=?err, "music push deferred until reconnect");
                false
            }
        };
        state.events.emit(crate::http::sse::CoreSseEvent::MusicDeviceSync {device_id:device});
        usize::from(pushed)
    }).buffer_unordered(8).fold(0usize, |sum,n| async move { sum+n }).await
}

async fn post_push_music_sources(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    Json(input): Json<PushMusicSourcesRequest>,
) -> Result<Json<Value>, ApiError> {
    let (results,pushed) = apply_music_push(&state,input,session.user_id).await?;
    Ok(Json(json!({"push_id":format!("mp_{}",new_id()),"results":results,
        "pushed_devices":pushed,"total_devices":results.len()})))
}

async fn apply_music_push(
    state:&AppState, mut input:PushMusicSourcesRequest, uid:i64,
) -> Result<(Vec<MusicDeviceSyncSummary>,usize),ApiError> {
    use crate::music::sources::{desired_bundle,set_desired};
    use gh_protocol::{MusicSourceItem,MAX_MUSIC_SOURCES};
    if !matches!(input.mode.as_str(),""|"replace"|"merge"|"remove"|"clear")
        || input.source_ids.len()>MAX_MUSIC_SOURCES
        || (!input.all_devices && input.device_ids.is_empty())
        || (input.mode=="remove" && input.source_ids.is_empty())
        || input.source_ids.iter().any(|id| id.trim().is_empty())
    { return Err(ApiError::bad_request("音源推送方式、目标或数量无效。")); }
    if input.mode=="clear" { input.source_ids.clear(); }
    input.source_ids.sort();
    input.source_ids.dedup();
    let hub = state.hub.clone();
    let (changed,skipped) = state.stores.main.write_result(move |tx| -> Result<_,ApiError> {
        let db = |e:rusqlite::Error| ApiError::from(crate::db::DbError::from(e));
        let mut targets = if input.all_devices {
            let mut query = tx.prepare("SELECT d.id FROM devices d JOIN device_credentials c ON c.device_id=d.id
                WHERE d.is_demo=0 AND c.revoked_at IS NULL AND d.platform IN ('windows','android')
                AND NOT EXISTS(SELECT 1 FROM device_ssh_credentials WHERE device_id=d.id)").map_err(db)?;
            let rows = query.query_map([], |r| r.get::<_,String>(0)).map_err(db)?;
            rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db)?
        } else {input.device_ids};
        targets.sort();
        targets.dedup();
        let mut added = Vec::new();
        if input.mode!="remove" {
            for id in &input.source_ids {
                let item = tx.query_row("SELECT id,name,version,priority,script_sha256,script_content
                    FROM music_sources WHERE id=?1 AND enabled=1 AND (?2 OR verify_status IN ('verified','partial'))",
                    params![id,input.force],|r|Ok(MusicSourceItem{
                        id:r.get(0)?,name:r.get(1)?,version:r.get(2)?,priority:r.get(3)?,
                        sha256:r.get(4)?,script:r.get(5)?,fetch_url:String::new(),
                        verified_platforms:vec![],failed_platforms:vec![],
                    })).optional().map_err(db)?.ok_or_else(||ApiError::bad_request("音源不存在、已停用或未通过验证。"))?;
                if item.script.trim().is_empty() || item.script.len()>MAX_MUSIC_SCRIPT
                    || sha256_hex(item.script.as_bytes())!=item.sha256 {
                    return Err(ApiError::conflict("音源脚本与保存的摘要不一致。"));
                }
                added.push(item);
            }
        }
        let mut changed = Vec::new();
        let mut skipped = Vec::new();
        for device in targets {
            if !crate::music::sync::eligible(tx,&device,None).map_err(db)? {
                return Err(ApiError::bad_request("设备不存在或不支持音源同步。"));
            }
            if input.sync_offline==Some(false) && !hub.get_peer(&device).is_some_and(|p|p.music_engine_ready) {
                skipped.push(device);
                continue;
            }
            let mut items = added.clone();
            if input.mode=="merge" || input.mode=="remove" {
                let (_,mut old) = desired_bundle(tx,&device).map_err(db)?;
                if input.mode=="remove" {
                    let before = old.len();
                    old.retain(|i| !input.source_ids.contains(&i.id));
                    let mut removed = old.len()!=before;
                    for id in &input.source_ids {
                        removed |= tx.execute("DELETE FROM device_music_sources WHERE device_id=?1 AND source_id=?2",
                            params![device,id]).map_err(db)? > 0;
                    }
                    if !removed {
                        let loaded:Option<String> = tx.query_row("SELECT loaded_sources_json FROM device_music_sync_state
                            WHERE device_id=?1 AND sync_state<>'pushing'",[&device],|r|r.get(0)).optional().map_err(db)?;
                        let rows = loaded.and_then(|s|serde_json::from_str::<Vec<Value>>(&s).ok()).unwrap_or_default();
                        if !rows.iter().any(|r| r["id"].as_str().is_some_and(|id|input.source_ids.iter().any(|s|s==id))) {continue;}
                    }
                    items = old;
                } else {
                    for item in old {
                        if !input.source_ids.contains(&item.id) && tx.query_row(
                            "SELECT EXISTS(SELECT 1 FROM music_sources WHERE id=?1)",[&item.id],|r| r.get::<_,bool>(0)).map_err(db)? {
                            items.push(item);
                        }
                    }
                }
            }
            if items.len()>MAX_MUSIC_SOURCES {return Err(ApiError::bad_request("单台设备最多可推送 16 个音源。"));}
            if input.mode!="remove" {
                tx.execute("DELETE FROM device_music_sources WHERE device_id=?1",[&device]).map_err(db)?;
                for item in &items {
                    tx.execute("INSERT INTO device_music_sources(device_id,source_id,priority,enabled,assigned_by,assigned_at)
                        VALUES(?1,?2,?3,1,?4,?5)",params![device,item.id,item.priority,uid,now_unix_ms()]).map_err(db)?;
                }
            }
            set_desired(tx,&device,&mut items).map_err(db)?;
            changed.push(device);
        }
        Ok((changed,skipped))
    }).await??;
    let pushed = deliver_music_bundles(state,&changed).await;
    let mut results = music_device_summaries(state,None,Some([changed,skipped.clone()].concat())).await?;
    for result in &mut results {
        if skipped.contains(&result.device_id) { result.sync_state="skipped_offline".into(); }
    }
    Ok((results,pushed))
}

async fn get_music_devices(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    Query(query): Query<std::collections::HashMap<String,String>>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(json!(music_device_summaries(&state,query.get("platform").cloned(),None).await?)))
}

async fn music_device_summaries(
    state:&AppState, platform:Option<String>, selected:Option<Vec<String>>,
) -> Result<Vec<MusicDeviceSyncSummary>,ApiError> {
    let mut list = state.stores.main.read(move |conn| {
        let mut stmt = conn.prepare(
            "SELECT d.id,d.name,d.platform,d.conn_state,COALESCE(s.sync_state,'idle'),
                COALESCE(s.desired_bundle_hash,''),COALESCE(s.applied_bundle_hash,''),
                COALESCE(s.last_sync_detail,''),COALESCE(s.loaded_sources_json,'[]'),
                COALESCE(s.last_operation_id,''),s.applied_at,COALESCE(s.desired_sources_json,'[]')
             FROM devices d JOIN device_credentials c ON c.device_id=d.id
             LEFT JOIN device_music_sync_state s ON s.device_id=d.id
             WHERE d.is_demo=0 AND c.revoked_at IS NULL AND d.platform IN ('windows','android')
                AND NOT EXISTS(SELECT 1 FROM device_ssh_credentials WHERE device_id=d.id)
                AND (?1='' OR d.platform=?1) ORDER BY d.name,d.id")?;
        let mut rows = stmt.query([platform.unwrap_or_default()])?;
        let mut out = Vec::new();
        while let Some(r) = rows.next()? {
            let device_id:String = r.get(0)?;
            if selected.as_ref().is_some_and(|ids|!ids.contains(&device_id)) {continue;}
            let name:String = r.get(1)?;
            let detail:String = r.get(7)?;
            let loaded_sources = serde_json::from_str::<Vec<Value>>(&r.get::<_,String>(8)?).unwrap_or_default();
            let desired = serde_json::from_str::<Vec<gh_protocol::MusicSourceItem>>(&r.get::<_,String>(11)?)
                .map_err(|_|rusqlite::Error::InvalidQuery)?;
            out.push(MusicDeviceSyncSummary{
                verify_ready:false,device_id,device_name:name.clone(),name,platform:r.get(2)?,conn_state:r.get(3)?,
                sync_state:r.get(4)?,desired_bundle_hash:r.get(5)?,applied_bundle_hash:r.get(6)?,
                detail:detail.clone(),last_sync_detail:detail,operation_id:r.get(9)?,applied_at:r.get(10)?,
                loaded_sources:Value::Array(loaded_sources),source_ids:desired.iter().map(|s|s.id.clone()).collect(),
                desired_sources:desired.iter().map(|s|json!({"id":s.id,"name":s.name,"version":s.version,
                    "priority":s.priority,"sha256":s.sha256})).collect(),
            });
        }
        Ok(out)
    }).await?;
    for item in &mut list {
        item.verify_ready=state.hub.get_peer(&item.device_id).is_some_and(|p|p.verify_max>0);
    }
    Ok(list)
}

async fn post_device_music_resync(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    AxumPath(device): AxumPath<String>,
) -> Result<(StatusCode,Json<Value>),ApiError> {
    let dev = device.clone();
    let exists = state.stores.main.write(move |tx| {
        if !crate::music::sync::eligible(tx,&dev,None)? {return Ok(false);}
        let (_,mut items) = crate::music::sources::desired_bundle(tx,&dev)?;
        crate::music::sources::set_desired(tx,&dev,&mut items)?;
        Ok(true)
    }).await?;
    if !exists {return Err(ApiError::not_found("未找到可同步的设备。"));}
    deliver_music_bundles(&state,std::slice::from_ref(&device)).await;
    Ok((StatusCode::ACCEPTED,Json(json!({"device_id":device}))))
}

async fn post_unbind_device_music_source(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    AxumPath((device,id)): AxumPath<(String,String)>,
) -> Result<Json<Value>, ApiError> {
    let (mut results,_) = apply_music_push(&state,PushMusicSourcesRequest{
        device_ids:vec![device],source_ids:vec![id],mode:"remove".into(),
        all_devices:false,force:false,sync_offline:Some(true),
    },session.user_id).await?;
    results.pop().map(|row|Json(json!(row))).ok_or_else(||ApiError::not_found("设备未绑定指定音源。"))
}

/// 供节点在音源包超限时按签名票据拉取单个音源脚本（`GET /api/agent/music/sources/:id`，对齐 Go `fetchMusicScript` + `AudioScript`）。
async fn get_agent_music_source_script(
    agent: AgentAuth,
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<MusicScriptFetchQuery>,
) -> Result<Response, ApiError> {
    let exp_secs = q
        .expires
        .parse::<i64>()
        .map_err(|_| ApiError::forbidden("音源脚本下载签名无效或已过期。"))?;
    if exp_secs <= now_unix_ms() / 1000
        || q.nonce.trim().is_empty()
        || q.operation.trim().is_empty()
    {
        return Err(ApiError::forbidden("音源脚本下载签名无效或已过期。"));
    }
    if !state.agent_keys.verify_audio_script_signature(
        &agent.device_id,
        &id,
        &q.sha256,
        &q.operation,
        &q.nonce,
        &q.expires,
        &q.signature,
    ) {
        return Err(ApiError::forbidden("音源脚本下载签名校验失败。"));
    }

    let peer = state
        .hub
        .get_peer(&agent.device_id)
        .ok_or_else(|| ApiError::forbidden("音源同步连接已失效。"))?;
    if !peer.script_tickets.lock().await.remove(&q.nonce) {
        return Err(ApiError::forbidden("音源脚本下载票据已失效。"));
    }
    let dev = agent.device_id.clone();
    let sid = id.clone();
    let expected_sha = q.sha256.clone();
    let expected_op = q.operation.clone();
    let script_opt: Option<String> = state
        .stores
        .main
        .read(move |conn| {
            let tx = conn.unchecked_transaction()?;
            if !crate::music::sync::eligible(&tx,&dev,Some(peer.conn_gen))? { return Ok(None); }
            let current:bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM device_music_sync_state
                WHERE device_id=?1 AND last_operation_id=?2 AND sync_state='pushing')",
                params![dev,expected_op],|r|r.get(0))?;
            if !current {return Ok(None);}
            let (_,items)=crate::music::sources::desired_bundle(&tx,&dev)?;
            Ok(items.into_iter().find(|item|item.id==sid && item.sha256==expected_sha).map(|item|item.script))
        })
        .await?;
    let Some(script) = script_opt else {
        return Err(ApiError::forbidden("当前设备无权拉取该音源脚本。"));
    };
    build_binary_response(script.into_bytes(), "application/octet-stream", true)
}

async fn post_tts_preview(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    Json(request): Json<Value>,
) -> Result<Response, ApiError> {
    let mut input: TtsSynthesizeRequest = serde_json::from_value(request.clone())
        .map_err(|_|ApiError::bad_request("试听参数无效。"))?;
    if input.text.chars().count()>300 {return Err(ApiError::bad_request("试听文本最多 300 字。"));}
    let mut cfg = crate::music::tts::preview_config(&state.stores.main, &input.device_id,&request)
        .await.map_err(ApiError::bad_request)?;
    if cfg.provider=="server_proxy" && cfg.edge_endpoint.starts_with("wss://") {
        cfg.provider="edge_tts".into();
    }
    if input.text.trim().is_empty() {
        input.text = "君不见，黄河之水天上来。".into();
    }
    let chunk = crate::music::speech::synthesize(cfg, input).await?;
    build_binary_response(chunk.audio, "audio/mpeg", true)
}

async fn post_agent_tts_synthesize(
    agent: AgentAuth,
    State(state): State<AppState>,
    Json(input): Json<TtsSynthesizeRequest>,
) -> Result<Json<Value>, ApiError> {
    use base64::Engine;
    let peer = state.hub.get_peer(&agent.device_id).filter(|p|p.tts_ready)
        .ok_or_else(||ApiError::forbidden("语音中转需要在线设备。"))?;
    if !state.hub.validate_peer_generation(&agent.device_id,peer.conn_gen).await {
        return Err(ApiError::forbidden("语音中转连接已失效。"));
    }
    if !matches!(input.style.as_str(),"default"|"poetry"|"document"|"news")
        || input.text.chars().count()>300 || input.text.trim().is_empty() {
        return Err(ApiError::bad_request("单段朗读文本须为 1–300 字且样式有效。"));
    }
    let mut cfg = load_effective_tts_config(&state.stores.main, &agent.device_id).await?;
    if cfg.provider != "server_proxy" || !cfg.edge_endpoint.starts_with("wss://") {
        return Err(ApiError::forbidden("该设备未启用控制器语音中转。"));
    }
    cfg.provider="edge_tts".into();
    let chunk = crate::music::speech::synthesize(cfg, input).await?;
    Ok(Json(json!({
        "audio": base64::engine::general_purpose::STANDARD.encode(chunk.audio),
        "voice": chunk.voice, "duration_ms": chunk.duration_ms, "subtitles": chunk.subtitles,
    })))
}

async fn push_music_bundle_to_device(state: &AppState, device_id: &str) -> Result<bool, ApiError> {
    Ok(crate::music::sync::sync_sources(&state.stores.main, &state.hub, device_id, None).await?)
}

/// 校验单个路径文件名片段，禁止目录穿越与非法分隔符。
fn validate_safe_filename(name: &str) -> Result<(), ApiError> {
    if name.is_empty()
        || name.len() > 128
        || name.contains("..")
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
    {
        return Err(ApiError::bad_request("文件名非法。"));
    }
    Ok(())
}

/// 构造带 Content-Type（及可选 `Cache-Control: no-store`）的二进制 HTTP 响应。
fn build_binary_response(
    bytes: Vec<u8>,
    content_type: &str,
    no_store: bool,
) -> Result<Response, ApiError> {
    let mut resp = Response::new(axum::body::Body::from(bytes));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(content_type)
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    if no_store {
        resp.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    Ok(resp)
}

/// 解析单段 HTTP `Range: bytes=<start>-<end?>` 头；返回 `Some((start, end_inclusive))`。
fn parse_single_byte_range(raw: &str, total: u64) -> Option<(u64, u64)> {
    if total == 0 {
        return None;
    }
    let spec = raw.trim().strip_prefix("bytes=")?.trim();
    if spec.contains(',') {
        return None;
    }
    let (start_s, end_s) = spec.split_once('-')?;
    let start: u64 = start_s.trim().parse().ok()?;
    if start >= total {
        return None;
    }
    let end = if end_s.trim().is_empty() {
        total - 1
    } else {
        let parsed: u64 = end_s.trim().parse().ok()?;
        if parsed < start {
            return None;
        }
        parsed.min(total - 1)
    };
    Some((start, end))
}

/// 从磁盘文件构造支持单段 HTTP `Range`（`206 Partial Content`）与 `Accept-Ranges: bytes` 的二进制响应。
fn build_range_file_response(
    path: &std::path::Path,
    range_header: Option<&str>,
    content_type: &str,
    no_store: bool,
) -> Result<Response, ApiError> {
    use std::io::{Read, Seek, SeekFrom};

    let mut file = fs::File::open(path).map_err(|_| ApiError::not_found("Core 更新包不存在。"))?;
    let total = file
        .metadata()
        .map_err(|_| ApiError::not_found("Core 更新包不存在。"))?
        .len();

    let Some(raw_range) = range_header else {
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(total as usize)
            .map_err(|_| ApiError::internal("分配更新包响应缓冲区失败。"))?;
        file.read_to_end(&mut bytes)
            .map_err(|_| ApiError::not_found("读取 Core 更新包失败。"))?;
        let mut resp = build_binary_response(bytes, content_type, no_store)?;
        resp.headers_mut()
            .insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        return Ok(resp);
    };

    let Some((start, end)) = parse_single_byte_range(raw_range, total) else {
        let mut resp = Response::new(axum::body::Body::empty());
        *resp.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
        if let Ok(val) = HeaderValue::from_str(&format!("bytes */{total}")) {
            resp.headers_mut().insert(header::CONTENT_RANGE, val);
        }
        resp.headers_mut()
            .insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        return Ok(resp);
    };

    let len = (end - start + 1) as usize;
    file.seek(SeekFrom::Start(start))
        .map_err(|_| ApiError::internal("定位更新包续传偏移失败。"))?;
    let mut chunk = vec![0u8; len];
    file.read_exact(&mut chunk)
        .map_err(|_| ApiError::internal("读取更新包续传片段失败。"))?;

    let mut resp = build_binary_response(chunk, content_type, no_store)?;
    *resp.status_mut() = StatusCode::PARTIAL_CONTENT;
    resp.headers_mut()
        .insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Ok(val) = HeaderValue::from_str(&format!("bytes {start}-{end}/{total}")) {
        resp.headers_mut().insert(header::CONTENT_RANGE, val);
    }
    Ok(resp)
}
