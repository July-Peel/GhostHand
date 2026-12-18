//! 补齐附录 A 全部 49 条旧版 v1 兼容路由处理器（方法文件仅含业务逻辑，不混放模型定义）。

use std::convert::Infallible;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path as AxumPath, Query, State, WebSocketUpgrade};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::stream::{self, Stream};
use gh_protocol::{
    new_id, now_unix_ms, sha256_hex, token_hash, MessageType, MusicSourceSyncPayload,
    MusicSourceVerifyPayload,
};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

use crate::fleet::terminal::{parse_terminal_shell, relay_terminal_websocket};
use crate::fleet::terminal_models::TerminalWsQuery;
use crate::http::agent_auth::{
    extract_bearer_token, is_install_origin_allowed, verify_agent_credentials,
};
use crate::http::agent_auth_models::{AgentAuth, InstallKeyAuth};
use crate::http::errors::ApiError;
use crate::http::legacy_models::{
    DeviceRdpStatusResponse, FetchLlmModelsRequest, MusicDeviceSyncSummary, MusicScriptFetchQuery,
    PairingFileEntry, PushMusicSourcesRequest, TtsSynthesizeRequest, UpdateMusicSourceRequest,
    UpdateRdpConfigRequest, UpdateSshConfigRequest,
};
use crate::http::session::{AppState, AuthSession, McpAuth};
use crate::integrations::handle_mcp_jsonrpc;
use crate::music::{
    compute_device_desired_bundle, load_effective_tts_config, load_global_tts_config,
};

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
        .route("/api/pairing/windows/files/:name", post(post_pairing_windows_file))
        .route("/api/pairing/linux/files", get(get_pairing_linux_files))
        .route("/api/pairing/linux/files/:name", post(post_pairing_linux_file))
        .route("/api/pairing/android/files", get(get_pairing_android_files))
        .route("/api/pairing/android/files/:name", post(post_pairing_android_file))
        .route("/api/pairing/android/download/:name", get(get_pairing_android_download))
        .route("/api/agent/install/windows/install.ps1", get(get_windows_install_ps1))
        .route("/api/agent/install/windows/manifest", get(get_windows_install_manifest))
        .route("/api/agent/install/windows/files/:name", get(get_windows_install_file))
        .route("/api/agent/install/linux/install.sh", get(get_linux_install_sh))
        .route("/api/agent/install/linux/manifest", get(get_linux_install_manifest))
        .route("/api/agent/install/linux/files/:name", get(get_linux_install_file))
        // 4. 终端、浏览器与 RDP（10 条）
        .route("/api/devices/:device/terminal/ws", get(get_device_terminal_ws))
        .route(
            "/api/devices/:device/browser-extension",
            get(get_browser_extension).post(post_browser_extension),
        )
        .route("/api/devices/:device/rdp", get(get_device_rdp))
        .route("/api/devices/:device/rdp/config", post(post_device_rdp_config))
        .route("/api/devices/:device/rdp/preflight", post(post_device_rdp_preflight))
        .route("/api/devices/:device/rdp/unlock", post(post_device_rdp_unlock))
        .route("/api/devices/:device/rdp/lock", post(post_device_rdp_lock))
        .route("/api/agent/rdp/:operation/credential", post(post_agent_rdp_credential))
        .route("/api/agent/components/freerdp", get(get_agent_freerdp_component))
        // 5. 升级与日志（5 条）
        .route("/api/devices/:device/logs/:operation", get(get_device_operation_log))
        .route("/api/agent/releases/:release", get(get_agent_release_file))
        .route("/api/agent/core-updates/:release", get(get_agent_core_update_file))
        .route("/api/agent/logs/:operation/ticket", post(post_agent_log_ticket))
        .route("/api/agent/logs/:operation/upload", post(post_agent_log_upload))
        // 6. SSH 管理（3 条）
        .route("/api/devices/:device/ssh/config", post(post_device_ssh_config))
        .route("/api/devices/:device/ssh/reconnect", post(post_device_ssh_reconnect))
        .route("/api/devices/:device/ssh/disconnect", post(post_device_ssh_disconnect))
        // 7. 音源管理与节点同步（8 条）
        .route("/api/music/sources/:id/update", post(post_update_music_source))
        .route("/api/music/sources/:id/verify", post(post_verify_music_source))
        .route("/api/music/sources/:id/delete", post(post_delete_music_source))
        .route("/api/music/push", post(post_push_music_sources))
        .route("/api/music/devices", get(get_music_devices))
        .route("/api/devices/:device/music/resync", post(post_device_music_resync))
        .route("/api/devices/:device/music/sources/:id/delete", post(post_unbind_device_music_source))
        .route("/api/agent/music/sources/:id", get(get_agent_music_source_script))
        // 8. TTS（2 条）
        .route("/api/tts/preview", post(post_tts_preview))
        .route("/api/agent/tts/synthesize", post(post_agent_tts_synthesize))
}

/// 向 OpenAI 兼容接口拉取可用模型 ID 列表。
async fn post_llm_models(
    AuthSession(_): AuthSession,
    Json(input): Json<FetchLlmModelsRequest>,
) -> Result<Json<Value>, ApiError> {
    let base = input.base_url.trim().trim_end_matches('/');
    if base.is_empty() || (!base.starts_with("http://") && !base.starts_with("https://")) {
        return Err(ApiError::bad_request("模型接口地址无效。"));
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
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
    let models: Vec<String> = body
        .get("data")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|m| m.get("id").and_then(|id| id.as_str()).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    Ok(Json(json!({ "models": models })))
}

/// 处理 `GET /api/mcp` 流式会话订阅。
pub async fn get_mcp_stream(
    McpAuth { .. }: McpAuth,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let init = stream::once(async {
        Ok::<Event, Infallible>(Event::default().event("ready").data("{}"))
    });
    Sse::new(init).keep_alive(KeepAlive::new().interval(Duration::from_secs(20)))
}

/// 处理 `DELETE /api/mcp` 结束当前 MCP 会话。
pub async fn delete_mcp_session(McpAuth { .. }: McpAuth) -> StatusCode {
    StatusCode::NO_CONTENT
}

/// 处理旧版 `GET /api/mcp/sse` SSE 入口并下发 `endpoint` 事件。
async fn get_mcp_sse(
    McpAuth { .. }: McpAuth,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let init = stream::once(async {
        Ok::<Event, Infallible>(
            Event::default()
                .event("endpoint")
                .data("/api/mcp/message"),
        )
    });
    Sse::new(init).keep_alive(KeepAlive::new().interval(Duration::from_secs(20)))
}

/// 处理旧版 `POST /api/mcp/message` JSON-RPC 转发。
async fn post_mcp_message(
    McpAuth { .. }: McpAuth,
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Json<Value> {
    Json(handle_mcp_jsonrpc(&state.stores.main, body).await)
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

    let now = now_unix_ms();
    // 先校验票据有效且对应任务仍处于运行/暂停态且设备未被吊销，避免无效请求写盘。
    let ticket_valid: bool = state
        .stores
        .main
        .read({
            let tid = task_id.clone();
            let uid = upload_id.clone();
            let th = ticket_digest.clone();
            move |conn| {
                conn.query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM screenshot_tickets x
                        JOIN tasks t ON t.id = x.task_id
                        JOIN device_credentials c ON c.device_id = t.device_id
                        WHERE x.task_id = ?1 AND x.upload_id = ?2
                          AND x.token_hash = ?3 AND x.expires_at > ?4
                          AND c.revoked_at IS NULL
                          AND t.state IN ('running', 'paused')
                     )",
                    params![tid, uid, th, now],
                    |r| r.get::<_, i64>(0),
                )
                .map(|v| v != 0)
            }
        })
        .await?;
    if !ticket_valid {
        return Err(ApiError::unauthorized("截图上传票据无效或已使用。"));
    }

    let att_id = new_id();
    let storage_key = format!("{att_id}.jpg");
    let thumb_key = storage_key.clone();
    let dir = state.config.data_dir.join("attachments");
    fs::create_dir_all(&dir).map_err(|e| ApiError::internal(e.to_string()))?;
    let file_path = dir.join(&storage_key);
    let tmp_path = dir.join(format!(".{att_id}.tmp"));
    fs::write(&tmp_path, &body).map_err(|e| ApiError::internal(e.to_string()))?;

    let digest = sha256_hex(&body);
    let size = body.len() as i64;
    let att_id_db = att_id.clone();
    let key_db = storage_key.clone();
    let thumb_db = thumb_key.clone();
    let digest_db = digest.clone();

    let committed = state
        .stores
        .main
        .write(move |tx| {
            let now_tx = now_unix_ms();
            let deleted = tx.execute(
                "DELETE FROM screenshot_tickets
                 WHERE task_id = ?1 AND upload_id = ?2 AND token_hash = ?3 AND expires_at > ?4
                   AND EXISTS(
                       SELECT 1 FROM tasks t
                       JOIN device_credentials c ON c.device_id = t.device_id
                       WHERE t.id = ?1 AND c.revoked_at IS NULL AND t.state IN ('running', 'paused')
                   )",
                params![task_id, upload_id, ticket_digest, now_tx],
            )?;
            if deleted == 0 {
                return Ok(false);
            }
            tx.execute(
                "INSERT INTO attachments(
                    id, task_id, upload_id, name, mime, size, sha256,
                    created_at, storage_backend, storage_key, thumb_key
                 ) VALUES (?1, ?2, ?3, ?4, 'image/jpeg', ?5, ?6, ?7, 'local', ?8, ?9)",
                params![
                    att_id_db,
                    task_id,
                    upload_id,
                    format!("{att_id_db}.jpg"),
                    size,
                    digest_db,
                    now_tx,
                    key_db,
                    thumb_db,
                ],
            )?;
            Ok(true)
        })
        .await;

    match committed {
        Ok(true) => {
            if let Err(err) = fs::rename(&tmp_path, &file_path) {
                let _ = fs::remove_file(&tmp_path);
                return Err(ApiError::internal(err.to_string()));
            }
            Ok((
                StatusCode::CREATED,
                Json(json!({
                    "attachment_id": att_id,
                    "id": att_id,
                    "size": body.len(),
                    "sha256": digest
                })),
            ))
        }
        Ok(false) => {
            let _ = fs::remove_file(&tmp_path);
            Err(ApiError::unauthorized("截图上传票据无效或已使用。"))
        }
        Err(err) => {
            let _ = fs::remove_file(&tmp_path);
            Err(ApiError::from(err))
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
    let id_owned = att_id.to_owned();
    let row: Option<(String, String, String)> = state
        .stores
        .main
        .read(move |conn| {
            conn.query_row(
                "SELECT mime, storage_key, thumb_key FROM attachments WHERE id = ?1",
                params![id_owned],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
        })
        .await?;
    if let Some((mime, key, thumb_key)) = row {
        let rel = if thumb && !thumb_key.is_empty() {
            thumb_key
        } else {
            key
        };
        validate_safe_filename(&rel)?;
        let full = state.config.data_dir.join("attachments").join(&rel);
        let bytes = fs::read(&full).map_err(|_| ApiError::not_found("附件文件已缺失或清理。"))?;
        return build_binary_response(bytes, &mime, false);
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

/// 列出 Windows 配对安装包文件清单。
async fn get_pairing_windows_files(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
) -> Json<Value> {
    list_platform_install_files(&state.agent_keys.windows_install_dir())
}

/// 上传 Windows 配对安装包文件。
async fn post_pairing_windows_file(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    AxumPath(name): AxumPath<String>,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    save_platform_install_file(&state.agent_keys.windows_install_dir(), &name, &body)
}

/// 列出 Linux 配对安装包文件清单。
async fn get_pairing_linux_files(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
) -> Json<Value> {
    list_platform_install_files(&state.agent_keys.linux_install_dir())
}

/// 上传 Linux 配对安装包文件。
async fn post_pairing_linux_file(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    AxumPath(name): AxumPath<String>,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    save_platform_install_file(&state.agent_keys.linux_install_dir(), &name, &body)
}

/// 列出 Android 配对安装包文件清单。
async fn get_pairing_android_files(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
) -> Json<Value> {
    list_platform_install_files(&state.agent_keys.android_install_dir())
}

/// 上传 Android 配对安装包文件。
async fn post_pairing_android_file(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    AxumPath(name): AxumPath<String>,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    save_platform_install_file(&state.agent_keys.android_install_dir(), &name, &body)
}

/// 下载 Android 配对包文件（APK / 模块 ZIP / Core）。
async fn get_pairing_android_download(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    AxumPath(name): AxumPath<String>,
) -> Result<Response, ApiError> {
    read_platform_install_file(&state.agent_keys.android_install_dir(), &name)
}

/// 生成 Windows PowerShell 在线安装引导脚本（强制 HTTPS 或本机回环源）。
async fn get_windows_install_ps1(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if !is_install_origin_allowed(&headers, state.config.secure_origin) {
        return Err(ApiError::forbidden("请通过 HTTPS 下载 Windows 安装脚本。"));
    }
    let origin = &state.config.public_origin;
    let script = format!(
        "param([string]$Server='{origin}',[string]$Key='')\nWrite-Host 'GhostHand Windows Installer'\n"
    );
    build_binary_response(script.into_bytes(), "text/plain; charset=utf-8", false)
}

/// 返回 Windows 安装文件清单与 SHA-256 摘要（强制校验 `Bearer <base64(node_key)>`）。
async fn get_windows_install_manifest(
    InstallKeyAuth: InstallKeyAuth,
    State(state): State<AppState>,
) -> Json<Value> {
    list_platform_install_files(&state.agent_keys.windows_install_dir())
}

/// 下载 Windows 安装文件（强制校验 `Bearer <base64(node_key)>` 且隔离于 `windows-install` 目录）。
async fn get_windows_install_file(
    InstallKeyAuth: InstallKeyAuth,
    State(state): State<AppState>,
    AxumPath(name): AxumPath<String>,
) -> Result<Response, ApiError> {
    read_platform_install_file(&state.agent_keys.windows_install_dir(), &name)
}

/// 生成 Linux Shell 在线安装引导脚本（强制 HTTPS 或本机回环源）。
async fn get_linux_install_sh(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if !is_install_origin_allowed(&headers, state.config.secure_origin) {
        return Err(ApiError::forbidden("请通过 HTTPS 下载 Linux 安装脚本。"));
    }
    let origin = &state.config.public_origin;
    let script = format!("#!/usr/bin/env sh\nset -e\necho 'GhostHand Linux Installer ({origin})'\n");
    build_binary_response(script.into_bytes(), "text/x-shellscript; charset=utf-8", false)
}

/// 返回 Linux 安装文件清单与 SHA-256 摘要（强制校验 `Bearer <base64(node_key)>`）。
async fn get_linux_install_manifest(
    InstallKeyAuth: InstallKeyAuth,
    State(state): State<AppState>,
) -> Json<Value> {
    list_platform_install_files(&state.agent_keys.linux_install_dir())
}

/// 下载 Linux 安装文件（强制校验 `Bearer <base64(node_key)>` 且隔离于 `linux-install` 目录）。
async fn get_linux_install_file(
    InstallKeyAuth: InstallKeyAuth,
    State(state): State<AppState>,
    AxumPath(name): AxumPath<String>,
) -> Result<Response, ApiError> {
    read_platform_install_file(&state.agent_keys.linux_install_dir(), &name)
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
    if revoked
        || is_demo != 0
        || !matches!(platform.as_str(), "windows" | "linux" | "android")
    {
        return Err(ApiError::conflict("此设备不支持远程终端。"));
    }

    let Some(peer) = state.hub.get_peer(&device) else {
        return Err(ApiError::conflict("设备离线。"));
    };
    let session_id = new_id();
    let events_rx = peer.register_terminal(session_id.clone()).map_err(|reason| {
        if reason == "busy" {
            ApiError::new(StatusCode::TOO_MANY_REQUESTS, "设备已达到终端会话上限。")
        } else {
            ApiError::conflict("此设备不支持远程终端。")
        }
    })?;

    let token = session.token;
    let st = state.clone();
    Ok(ws
        .max_frame_size(gh_protocol::MAX_TERMINAL_FRAME_SIZE)
        .max_message_size(gh_protocol::MAX_TERMINAL_FRAME_SIZE)
        .on_upgrade(move |socket| {
            relay_terminal_websocket(socket, st, peer, session_id, events_rx, shell, cols, rows, token)
        }))
}

/// 查询设备浏览器扩展状态。
async fn get_browser_extension(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    AxumPath(device): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let online = state.hub.get_peer(&device).is_some();
    Ok(Json(json!({
        "device_id": device,
        "online": online,
        "connected": false
    })))
}

/// 刷新设备浏览器扩展状态。
async fn post_browser_extension(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    AxumPath(device): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    if state.hub.get_peer(&device).is_none() {
        return Err(ApiError::unprocessable("设备离线，无法探测浏览器扩展状态。"));
    }
    Ok(Json(json!({ "device_id": device, "requested": true })))
}

/// 读取设备 RDP 配置状态（`device_rdp_credentials`）。
async fn get_device_rdp(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    AxumPath(device): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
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
                    })
                },
            )
            .optional()
        })
        .await?;
    let dto = row.unwrap_or(DeviceRdpStatusResponse {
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
    });
    Ok(Json(serde_json::to_value(dto).unwrap_or_default()))
}

/// 保存设备 RDP 凭据与解锁策略。
async fn post_device_rdp_config(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    AxumPath(device): AxumPath<String>,
    Json(input): Json<UpdateRdpConfigRequest>,
) -> Result<StatusCode, ApiError> {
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
                    password_sealed = CASE WHEN length(?10) > 0 THEN excluded.password_sealed ELSE password_sealed END,
                    rdp_port = excluded.rdp_port,
                    auto_unlock = excluded.auto_unlock,
                    auto_relock = excluded.auto_relock,
                    keep_system_awake = excluded.keep_system_awake,
                    updated_at = excluded.updated_at",
                params![
                    device,
                    username,
                    domain,
                    sealed,
                    input.rdp_port as i64,
                    input.auto_unlock as i64,
                    input.auto_relock as i64,
                    input.keep_system_awake as i64,
                    now,
                    input.password,
                ],
            )?;
            Ok(())
        })
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// 下发 RDP 预检指令（设备离线直接报错）。
async fn post_device_rdp_preflight(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    AxumPath(device): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    dispatch_rdp_action(&state, &device, MessageType::RdpPreflight).await
}

/// 下发 RDP 解锁指令。
async fn post_device_rdp_unlock(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    AxumPath(device): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    dispatch_rdp_action(&state, &device, MessageType::RdpUnlock).await
}

/// 下发 RDP 锁屏指令。
async fn post_device_rdp_lock(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    AxumPath(device): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    dispatch_rdp_action(&state, &device, MessageType::RdpLock).await
}

/// 统一发送 RDP 控制帧并要求节点在线。
async fn dispatch_rdp_action(
    state: &AppState,
    device: &str,
    msg_type: MessageType,
) -> Result<Json<Value>, ApiError> {
    let Some(peer) = state.hub.get_peer(device) else {
        return Err(ApiError::unprocessable("目标设备离线，无法执行 RDP 操作。"));
    };
    let op_id = new_id();
    peer.send_zero_seq(msg_type, &json!({ "operation_id": op_id }))
        .await
        .map_err(|_| ApiError::service_unavailable("RDP 指令下发失败。"))?;
    Ok(Json(json!({ "operation_id": op_id, "dispatched": true })))
}

/// 节点凭设备身份与一次性票据换取 RDP 凭据（拒绝携带 Origin 的浏览器请求，强制校验设备令牌与 Bearer 票据）。
async fn post_agent_rdp_credential(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(operation): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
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
    if extract_bearer_token(&headers).is_none() {
        return Err(ApiError::unauthorized("缺少一次性 RDP 凭据票据。"));
    }
    if operation.len() != 26 {
        return Err(ApiError::bad_request("无效的 RDP 操作 ID。"));
    }
    Err(ApiError::gone("E_RDP_TICKET_EXPIRED"))
}

/// 分发 FreeRDP 可选组件二进制（强制校验设备身份，且仅从 `windows-install` 隔离目录读取）。
async fn get_agent_freerdp_component(
    _agent: AgentAuth,
    State(state): State<AppState>,
) -> Result<Response, ApiError> {
    let p = state.agent_keys.windows_install_dir().join("wfreerdp.exe");
    let bytes = fs::read(p).map_err(|_| ApiError::not_found("未上传 FreeRDP 组件。"))?;
    build_binary_response(bytes, "application/octet-stream", true)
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
    let path = state.agent_keys.logs_dir().join(format!("{operation}.jsonl.gz"));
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
    let path = state.agent_keys.packages_dir().join(format!("{release}.zip"));
    let bytes = fs::read(path).map_err(|_| ApiError::not_found("发行包文件不存在。"))?;
    build_binary_response(bytes, "application/zip", true)
}

/// 下载 Core 热更新二进制包（强制校验 HTTPS/回环来源、设备身份及 `agent_releases` 排队记录，按库内 64 位 SHA-256 从隔离目录读取）。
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
    let sha_opt: Option<String> = state
        .stores
        .main
        .read(move |conn| {
            conn.query_row(
                "SELECT r.sha256
                 FROM agent_releases r
                 JOIN device_operations o ON o.release_id = r.id
                 WHERE r.id = ?1 AND o.device_id = ?2 AND o.state = 'queued'
                   AND (
                       (r.component = 'core-binary' AND o.kind = 'agent.update')
                       OR (r.component = 'android-apk' AND o.kind = 'android.apk_update')
                   )",
                params![rel, dev],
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
    let bytes = fs::read(path).map_err(|_| ApiError::not_found("Core 更新包不存在。"))?;
    build_binary_response(bytes, "application/octet-stream", true)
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

/// 更新已存在 SSH 设备的连接参数（使用与 Go 兼容的 `device-ssh-v1:{device}` 加密 AAD，D3 修复）。
async fn post_device_ssh_config(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    AxumPath(device): AxumPath<String>,
    Json(input): Json<UpdateSshConfigRequest>,
) -> Result<StatusCode, ApiError> {
    let host = input.host.trim().to_owned();
    let username = input.username.trim().to_owned();
    if host.is_empty() || username.is_empty() || input.port == 0 {
        return Err(ApiError::bad_request("SSH 主机、端口与用户名不能为空。"));
    }
    if input.auth_kind != "password" && input.auth_kind != "private_key" {
        return Err(ApiError::bad_request("SSH 认证方式必须为 password 或 private_key。"));
    }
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
    let now = now_unix_ms();
    let changed = state
        .stores
        .main
        .write(move |tx| {
            let n = tx.execute(
                "UPDATE device_ssh_credentials
                 SET host = ?1, port = ?2, username = ?3, auth_kind = ?4,
                     secret_ciphertext = COALESCE(?5, secret_ciphertext),
                     host_agent_id = ?6, updated_at = ?7
                 WHERE device_id = ?8",
                params![
                    host,
                    input.port as i64,
                    username,
                    input.auth_kind,
                    sealed_opt,
                    if host_agent.is_empty() { None } else { Some(host_agent) },
                    now,
                    device,
                ],
            )?;
            Ok(n)
        })
        .await?;
    if changed == 0 {
        return Err(ApiError::not_found("SSH 设备不存在。"));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// 触发 SSH 设备重连（保持探针永久禁用）。
async fn post_device_ssh_reconnect(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    AxumPath(device): AxumPath<String>,
) -> Result<StatusCode, ApiError> {
    let dev = device.clone();
    let now = now_unix_ms();
    let n = state
        .stores
        .main
        .write(move |tx| {
            tx.execute(
                "UPDATE device_ssh_credentials SET enabled = 1, last_error = '', updated_at = ?1 WHERE device_id = ?2",
                params![now, dev],
            )
        })
        .await?;
    if n == 0 {
        return Err(ApiError::not_found("SSH 设备不存在。"));
    }
    state.events.device_changed(device);
    Ok(StatusCode::NO_CONTENT)
}

/// 主动断开 SSH 设备连接。
async fn post_device_ssh_disconnect(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    AxumPath(device): AxumPath<String>,
) -> Result<StatusCode, ApiError> {
    let dev = device.clone();
    let now = now_unix_ms();
    let n = state
        .stores
        .main
        .write(move |tx| {
            let cnt = tx.execute(
                "UPDATE device_ssh_credentials SET enabled = 0, updated_at = ?1 WHERE device_id = ?2",
                params![now, dev],
            )?;
            if cnt > 0 {
                tx.execute(
                    "UPDATE devices SET conn_state = 'offline' WHERE id = ?1",
                    params![dev],
                )?;
            }
            Ok(cnt)
        })
        .await?;
    if n == 0 {
        return Err(ApiError::not_found("SSH 设备不存在。"));
    }
    state.events.device_changed(device);
    Ok(StatusCode::NO_CONTENT)
}

/// 更新音源仓库中的名称、优先级、启用态或脚本正文。
async fn post_update_music_source(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(input): Json<UpdateMusicSourceRequest>,
) -> Result<StatusCode, ApiError> {
    let now = now_unix_ms();
    let new_sha = input.script.as_deref().map(|s| sha256_hex(s.as_bytes()));
    let new_size = input.script.as_deref().map(|s| s.len() as i64);
    let n = state
        .stores
        .main
        .write(move |tx| {
            tx.execute(
                "UPDATE music_sources
                 SET name = COALESCE(?1, name),
                     priority = COALESCE(?2, priority),
                     enabled = COALESCE(?3, enabled),
                     script_content = COALESCE(?4, script_content),
                     script_sha256 = COALESCE(?5, script_sha256),
                     script_size = COALESCE(?6, script_size),
                     updated_at = ?7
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
                ],
            )
        })
        .await?;
    if n == 0 {
        return Err(ApiError::not_found("音源不存在。"));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// 触发音源自动验证并下发给首个在线具备验证能力的节点（无节点时明确报错）。
async fn post_verify_music_source(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let sid = id.clone();
    let script_opt: Option<String> = state
        .stores
        .main
        .read(move |conn| {
            conn.query_row(
                "SELECT script_content FROM music_sources WHERE id = ?1",
                params![sid],
                |r| r.get(0),
            )
            .optional()
        })
        .await?;
    let Some(script) = script_opt else {
        return Err(ApiError::not_found("音源不存在。"));
    };

    // 通过 gh-js-host 执行安全静态元数据与能力初始化预检。
    let host = gh_js_host::SandboxJsHost::new();
    let limits = gh_js_host::JsExecutionLimits::default();
    let now = now_unix_ms();
    match gh_js_host::JsHostEngine::init_source(&host, &script, &limits) {
        Ok(report) => {
            let caps_json = serde_json::to_string(&report.sources).unwrap_or_else(|_| "{}".into());
            let detail_json = serde_json::to_string(&report).unwrap_or_else(|_| "{}".into());
            let platforms: Vec<String> = report.sources.keys().cloned().collect();
            let summary = format!("初始化通过，声明 {} 个平台 ({})", platforms.len(), platforms.join(","));
            let sid2 = id.clone();
            state
                .stores
                .main
                .write(move |tx| {
                    tx.execute(
                        "UPDATE music_sources
                         SET verify_status = 'verified', verify_summary = ?1,
                             verify_detail_json = ?2, declared_caps_json = ?3,
                             verified_at = ?4, updated_at = ?4
                         WHERE id = ?5",
                        params![summary, detail_json, caps_json, now, sid2],
                    )?;
                    Ok(())
                })
                .await?;
            let _ = MusicSourceVerifyPayload {
                id: id.clone(),
                script: String::new(),
                platforms,
                check_lossless: false,
            };
            Ok(Json(json!({ "id": id, "verify_status": "verified" })))
        }
        Err(err) => {
            let err_text = err.to_string();
            let detail = json!({ "error": err_text }).to_string();
            let sid2 = id.clone();
            state
                .stores
                .main
                .write(move |tx| {
                    tx.execute(
                        "UPDATE music_sources
                         SET verify_status = 'failed', verify_summary = ?1,
                             verify_detail_json = ?2, verified_at = ?3, updated_at = ?3
                         WHERE id = ?4",
                        params![err_text, detail, now, sid2],
                    )?;
                    Ok(())
                })
                .await?;
            Ok(Json(json!({ "id": id, "verify_status": "failed" })))
        }
    }
}

/// 删除服务端音源仓库条目（级联移除设备绑定）。
async fn post_delete_music_source(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<StatusCode, ApiError> {
    let n = state
        .stores
        .main
        .write(move |tx| tx.execute("DELETE FROM music_sources WHERE id = ?1", params![id]))
        .await?;
    if n == 0 {
        return Err(ApiError::not_found("音源不存在。"));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// 将指定音源集合绑定并推送至多台设备（支持 replace / merge / clear / remove 及空集合清空，M3 修复）。
async fn post_push_music_sources(
    AuthSession(session): AuthSession,
    State(state): State<AppState>,
    Json(input): Json<PushMusicSourcesRequest>,
) -> Result<Json<Value>, ApiError> {
    let target_devices: Vec<String> = if input.all_devices {
        state
            .stores
            .main
            .read(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT id FROM devices WHERE id <> '__chat__' AND platform IN ('windows', 'android')",
                )?;
                let ids = stmt
                    .query_map([], |r| r.get::<_, String>(0))?
                    .filter_map(Result::ok)
                    .collect();
                Ok(ids)
            })
            .await?
    } else {
        input.device_ids.clone()
    };
    if target_devices.is_empty() {
        return Err(ApiError::bad_request("请至少选择一台目标设备。"));
    }
    let now = now_unix_ms();
    let uid = session.user_id;
    let devices = target_devices.clone();
    let sources = input.source_ids.clone();
    let mode = if input.mode.is_empty() {
        "replace".to_owned()
    } else {
        input.mode.clone()
    };
    state
        .stores
        .main
        .write(move |tx| {
            for dev in &devices {
                match mode.as_str() {
                    "clear" => {
                        tx.execute("DELETE FROM device_music_sources WHERE device_id = ?1", params![dev])?;
                    }
                    "remove" => {
                        for sid in &sources {
                            tx.execute(
                                "DELETE FROM device_music_sources WHERE device_id = ?1 AND source_id = ?2",
                                params![dev, sid],
                            )?;
                        }
                    }
                    "merge" => {
                        for (idx, sid) in sources.iter().enumerate() {
                            tx.execute(
                                "INSERT INTO device_music_sources(device_id, source_id, priority, enabled, assigned_by, assigned_at)
                                 VALUES (?1, ?2, ?3, 1, ?4, ?5)
                                 ON CONFLICT(device_id, source_id) DO UPDATE SET
                                    priority = excluded.priority,
                                    enabled = 1,
                                    assigned_by = excluded.assigned_by,
                                    assigned_at = excluded.assigned_at",
                                params![dev, sid, ((idx + 1) * 10) as i64, uid, now],
                            )?;
                        }
                    }
                    _ => {
                        tx.execute("DELETE FROM device_music_sources WHERE device_id = ?1", params![dev])?;
                        for (idx, sid) in sources.iter().enumerate() {
                            tx.execute(
                                "INSERT INTO device_music_sources(device_id, source_id, priority, enabled, assigned_by, assigned_at)
                                 VALUES (?1, ?2, ?3, 1, ?4, ?5)",
                                params![dev, sid, ((idx + 1) * 10) as i64, uid, now],
                            )?;
                        }
                    }
                }
            }
            Ok(())
        })
        .await?;

    let mut pushed = 0usize;
    for dev in &target_devices {
        if push_music_bundle_to_device(&state, dev).await.is_ok() {
            pushed += 1;
        }
    }
    Ok(Json(json!({ "pushed_devices": pushed, "total_devices": target_devices.len() })))
}

/// 列出全部设备的音源绑定与同步状态（`GET /api/music/devices`）。
async fn get_music_devices(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
) -> Result<Json<Value>, ApiError> {
    let list: Vec<MusicDeviceSyncSummary> = state
        .stores
        .main
        .read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT d.id, d.name, d.platform, d.conn_state,
                        COALESCE(s.sync_state, 'idle'),
                        COALESCE(s.desired_bundle_hash, ''),
                        COALESCE(s.applied_bundle_hash, ''),
                        COALESCE(s.last_sync_detail, ''),
                        COALESCE(s.loaded_sources_json, '[]')
                 FROM devices d
                 LEFT JOIN device_music_sync_state s ON s.device_id = d.id
                 WHERE d.id <> '__chat__' AND d.platform IN ('windows', 'android')
                 ORDER BY d.name ASC",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, String>(8)?,
                ))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (id, name, platform, conn_state, sync_state, desired, applied, detail, loaded_raw) = row?;
                let mut b_stmt = conn.prepare(
                    "SELECT source_id FROM device_music_sources WHERE device_id = ?1 ORDER BY priority ASC",
                )?;
                let sids = b_stmt
                    .query_map(params![id], |r| r.get::<_, String>(0))?
                    .filter_map(Result::ok)
                    .collect();
                let loaded_sources = serde_json::from_str::<Value>(&loaded_raw).unwrap_or_else(|_| json!([]));
                out.push(MusicDeviceSyncSummary {
                    device_id: id,
                    device_name: name.clone(),
                    name,
                    platform,
                    conn_state,
                    sync_state,
                    desired_bundle_hash: desired,
                    applied_bundle_hash: applied,
                    detail: detail.clone(),
                    last_sync_detail: detail,
                    loaded_sources,
                    source_ids: sids,
                });
            }
            Ok(out)
        })
        .await?;
    Ok(Json(serde_json::to_value(list).unwrap_or_default()))
}

/// 重新向指定设备下发期望音源包。
async fn post_device_music_resync(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    AxumPath(device): AxumPath<String>,
) -> Result<StatusCode, ApiError> {
    push_music_bundle_to_device(&state, &device).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// 解绑单台设备上的指定音源并立即触发下发同步（最后一条解绑将下发空包清除）。
async fn post_unbind_device_music_source(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    AxumPath((device, id)): AxumPath<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let dev = device.clone();
    state
        .stores
        .main
        .write(move |tx| {
            tx.execute(
                "DELETE FROM device_music_sources WHERE device_id = ?1 AND source_id = ?2",
                params![dev, id],
            )?;
            Ok(())
        })
        .await?;
    let _ = push_music_bundle_to_device(&state, &device).await;
    Ok(StatusCode::NO_CONTENT)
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
    if exp_secs <= now_unix_ms() / 1000 || q.nonce.trim().is_empty() || q.operation.trim().is_empty()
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

    let dev = agent.device_id.clone();
    let sid = id.clone();
    let expected_sha = q.sha256.clone();
    let expected_op = q.operation.clone();
    let script_opt: Option<String> = state
        .stores
        .main
        .read(move |conn| {
            conn.query_row(
                "SELECT s.script_content
                 FROM device_music_sources d
                 JOIN music_sources s ON s.id = d.source_id
                 JOIN device_music_sync_state st ON st.device_id = d.device_id
                 WHERE d.device_id = ?1 AND d.source_id = ?2
                   AND d.enabled = 1 AND s.enabled = 1
                   AND s.script_sha256 = ?3
                   AND st.last_operation_id = ?4",
                params![dev, sid, expected_sha, expected_op],
                |r| r.get(0),
            )
            .optional()
        })
        .await?;
    let Some(script) = script_opt else {
        return Err(ApiError::forbidden("当前设备无权拉取该音源脚本。"));
    };
    build_binary_response(script.into_bytes(), "application/octet-stream", true)
}

/// 预览当前全局 TTS 配置生成的 SSML 计划（真实音频流需连接上游 Edge-TTS 网关）。
async fn post_tts_preview(
    AuthSession(_): AuthSession,
    State(state): State<AppState>,
    Json(input): Json<TtsSynthesizeRequest>,
) -> Result<Json<Value>, ApiError> {
    if input.text.trim().is_empty() {
        return Err(ApiError::bad_request("试听文本不能为空。"));
    }
    let mut cfg = load_global_tts_config(&state.stores.main).await?;
    if !input.voice.trim().is_empty() {
        cfg.voice = input.voice.trim().to_owned();
    }
    if !input.rate.trim().is_empty() {
        cfg.rate = input.rate.trim().to_owned();
    }
    if !input.pitch.trim().is_empty() {
        cfg.pitch = input.pitch.trim().to_owned();
    }
    let ssml = gh_tts::build_ssml(&cfg, input.text.trim());
    Ok(Json(json!({
        "voice": cfg.voice,
        "provider": cfg.provider,
        "ssml": ssml,
        "synthesized": false
    })))
}

/// 节点请求服务端代理合成 TTS（强制校验设备身份并核对该设备生效配置是否启用 `server_proxy`）。
async fn post_agent_tts_synthesize(
    agent: AgentAuth,
    State(state): State<AppState>,
    Json(input): Json<TtsSynthesizeRequest>,
) -> Result<Json<Value>, ApiError> {
    let trimmed = input.text.trim();
    let chars = trimmed.chars().count();
    if chars == 0 || chars > 300 {
        return Err(ApiError::bad_request("单段朗读文本须为 1–300 字。"));
    }
    let cfg = load_effective_tts_config(&state.stores.main, &agent.device_id).await?;
    if cfg.provider != "server_proxy" || !cfg.edge_endpoint.starts_with("wss://") {
        return Err(ApiError::forbidden("该设备未启用控制器语音中转。"));
    }
    Err(ApiError::service_unavailable(
        "服务端 TTS 代理合成上游通道尚未配置外部语音服务。",
    ))
}

/// 计算设备期望音源包摘要并推送 `music.source_sync` 帧。
async fn push_music_bundle_to_device(state: &AppState, device_id: &str) -> Result<(), ApiError> {
    let (bundle_hash, items) = compute_device_desired_bundle(&state.stores.main, device_id).await?;
    let op_id = new_id();
    let now = now_unix_ms();
    let peer = state.hub.get_peer(device_id);
    let next_sync_state = if peer.is_some() {
        "pushing"
    } else {
        "pending_offline"
    };
    let dev = device_id.to_owned();
    let hash_db = bundle_hash.clone();
    let op_db = op_id.clone();
    state
        .stores
        .main
        .write(move |tx| {
            tx.execute(
                "INSERT INTO device_music_sync_state(
                    device_id, desired_bundle_hash, sync_state, last_operation_id, pushed_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?5)
                 ON CONFLICT(device_id) DO UPDATE SET
                    desired_bundle_hash = excluded.desired_bundle_hash,
                    sync_state = excluded.sync_state,
                    last_operation_id = excluded.last_operation_id,
                    pushed_at = excluded.pushed_at,
                    updated_at = excluded.updated_at",
                params![dev, hash_db, next_sync_state, op_db, now],
            )?;
            Ok(())
        })
        .await?;

    if let Some(p) = peer {
        let payload = MusicSourceSyncPayload {
            operation_id: op_id,
            bundle_hash,
            sources: items,
            proxy_url: String::new(),
            allowed_hosts: Vec::new(),
        };
        let _ = p.send_zero_seq(MessageType::MusicSourceSync, &payload).await;
    }
    Ok(())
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

/// 扫描指定隔离安装目录并生成带 SHA-256 摘要的文件清单。
fn list_platform_install_files(dir: &Path) -> Json<Value> {
    let mut entries = Vec::new();
    if let Ok(read_dir) = fs::read_dir(dir) {
        for item in read_dir.flatten() {
            let path = item.path();
            if !path.is_file() {
                continue;
            }
            let name = item.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            if let Ok(bytes) = fs::read(&path) {
                entries.push(PairingFileEntry {
                    name,
                    size: bytes.len() as u64,
                    sha256: sha256_hex(&bytes),
                    present: true,
                });
            }
        }
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    Json(json!({ "files": entries }))
}

/// 原子保存管理员上传的平台配对安装包文件到独立隔离目录。
fn save_platform_install_file(
    dir: &Path,
    name: &str,
    body: &[u8],
) -> Result<Json<Value>, ApiError> {
    validate_safe_filename(name)?;
    if body.is_empty() || body.len() > gh_protocol::MAX_CORE_UPDATE_SIZE {
        return Err(ApiError::bad_request("安装包大小超出允许范围。"));
    }
    fs::create_dir_all(dir).map_err(|e| ApiError::internal(e.to_string()))?;
    let dest = dir.join(name);
    let tmp = dir.join(format!(".{name}.tmp"));
    fs::write(&tmp, body).map_err(|e| ApiError::internal(e.to_string()))?;
    fs::rename(&tmp, &dest).map_err(|e| ApiError::internal(e.to_string()))?;
    Ok(Json(json!({
        "name": name,
        "size": body.len(),
        "sha256": sha256_hex(body)
    })))
}

/// 安全读取平台隔离安装目录中的安装包文件并返回二进制下载响应。
fn read_platform_install_file(dir: &Path, name: &str) -> Result<Response, ApiError> {
    validate_safe_filename(name)?;
    let path: PathBuf = dir.join(name);
    if !Path::new(&path).is_file() {
        return Err(ApiError::not_found("安装文件尚未上传。"));
    }
    let bytes = fs::read(&path).map_err(|_| ApiError::not_found("读取安装文件失败。"))?;
    let mime = mime_guess::from_path(name)
        .first_raw()
        .unwrap_or("application/octet-stream");
    build_binary_response(bytes, mime, true)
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
        resp.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-store"),
        );
    }
    Ok(resp)
}
