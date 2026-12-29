//! Interactive file operations only. Never persist or replay requests in the task outbox.
use crate::agents::peer::{ConnectedPeer, ReplySource};
use crate::fleet::{direct_files_pooled, SshTransportMode};
use crate::http::{ApiError, AppState, AuthSession};
use axum::{
    extract::{Path, State},
    Json,
};
use gh_files::{Call, Operation, Request};
use gh_protocol::{new_id, now_unix_ms, MessageType, SshSessionPhase};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::time::Duration;

pub(super) async fn files(
    AuthSession(auth_session): AuthSession,
    State(state): State<AppState>,
    Path(device): Path<String>,
    Json(req): Json<Request>,
) -> Result<Json<Value>, ApiError> {
    let key = device.clone();
    let (platform, ssh, generation): (String, bool, u64) = state.stores.main.read(move |db| {
        db.query_row(
            "SELECT d.platform, s.device_id IS NOT NULL, d.conn_gen
             FROM devices d LEFT JOIN device_ssh_credentials s ON s.device_id=d.id
             LEFT JOIN device_credentials c ON c.device_id=d.id
             WHERE d.id=?1 AND d.is_demo=0 AND d.platform IN ('windows','linux','android')
               AND c.revoked_at IS NULL AND (s.enabled=1 OR (s.device_id IS NULL AND c.device_id IS NOT NULL))",
            [key], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        ).optional()
    }).await?.ok_or_else(|| ApiError::forbidden("此设备不可用或访问权限已撤销。"))?;
    req.validate(!ssh && platform == "windows")
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    let audit_info = audit_action(&req);
    let run = async {
        if !ssh {
            let peer = state
                .hub
                .get_peer(&device)
                .filter(|p| p.conn_gen == generation)
                .ok_or_else(|| ApiError::conflict("设备离线。"))?;
            return forward(peer, String::new(), 0, req).await;
        }
        let session = state
            .ssh_sessions
            .get(&device)
            .filter(|s| s.phase == SshSessionPhase::Ready && !s.host_key_fp.is_empty())
            .ok_or_else(|| ApiError::conflict("请先连接 SSH 并确认主机指纹。"))?;
        let generation = session.generation;
        let _activity = state
            .ssh_sessions
            .begin_operation(&device, generation)
            .await
            .ok_or_else(|| ApiError::conflict("SSH 连接已变更，请重新连接。"))?;
        let result = match session.mode {
            SshTransportMode::Direct => {
                static CONNECTIONS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(12);
                let _permit = CONNECTIONS
                    .try_acquire()
                    .map_err(|_| ApiError::too_many_requests("文件连接繁忙。"))?;
                direct_files_pooled(&state, &device, generation, &req)
                    .await
                    .map_err(ApiError::conflict)?
            }
            SshTransportMode::HostAgent {
                host_agent_id,
                host_conn_gen,
                ..
            } => {
                let peer = state
                    .hub
                    .get_peer(&host_agent_id)
                    .filter(|p| p.conn_gen == host_conn_gen)
                    .ok_or_else(|| ApiError::conflict("托管 SSH 的 Agent 已断开。"))?;
                forward(peer, device.clone(), generation, req).await?
            }
        };
        if !state
            .ssh_sessions
            .get(&device)
            .is_some_and(|s| s.generation == generation && s.phase == SshSessionPhase::Ready)
        {
            return Err(ApiError::conflict("SSH 连接已变更，请刷新确认操作结果。"));
        }
        Ok(result)
    };
    let output = tokio::time::timeout(Duration::from_secs(120), run)
        .await
        .map_err(|_| ApiError::service_unavailable("文件操作超时，请刷新确认操作结果。"))??;
    if let Some((action, detail)) = audit_info {
        let uid = auth_session.user_id;
        let dev = device.clone();
        let detail_json = detail.to_string();
        let now = now_unix_ms();
        let _ = state
            .stores
            .main
            .write(move |db| {
                db.execute(
                    "INSERT INTO audit_logs(user_id, device_id, action, detail_json, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![uid, dev, action, detail_json, now],
                )?;
                Ok(())
            })
            .await;
    }
    Ok(Json(output))
}

fn audit_action(req: &Request) -> Option<(&'static str, Value)> {
    match req.op {
        Operation::Commit => Some((
            "file.commit",
            json!({
                "path": req.path,
                "size": req.offset,
                "edit": req.expected.is_some(),
                "overwrite": req.overwrite,
            }),
        )),
        Operation::Mkdir => Some(("file.mkdir", json!({ "path": req.path }))),
        Operation::Delete => Some(("file.delete", json!({ "path": req.path }))),
        Operation::Rename => Some((
            "file.rename",
            json!({ "path": req.path, "destination": req.destination }),
        )),
        Operation::Move => Some((
            "file.move",
            json!({ "path": req.path, "destination": req.destination }),
        )),
        Operation::Copy => Some((
            "file.copy",
            json!({ "path": req.path, "destination": req.destination }),
        )),
        _ => None,
    }
}

async fn forward(
    peer: ConnectedPeer,
    target: String,
    generation: u64,
    request: Request,
) -> Result<Value, ApiError> {
    if !peer.file_operations {
        return Err(ApiError::conflict(
            "请先升级设备或中转主机的 Agent 以支持文件管理。",
        ));
    }
    let id = new_id();
    let reply = peer
        .register_scoped_pending(
            id.clone(),
            None,
            ReplySource::Files {
                target: target.clone(),
                generation,
            },
        )
        .map_err(ApiError::conflict)?;
    peer.send_zero_seq(
        MessageType::FileRequest,
        &Call {
            id,
            target,
            generation,
            request,
        },
    )
    .await
    .map_err(ApiError::conflict)?;
    let result = reply
        .await
        .map_err(|_| ApiError::conflict("文件连接已断开，请刷新确认操作结果。"))?;
    if !result.error.is_empty() {
        let message = match result.error.as_str() {
            gh_protocol::E_SSH_SFTP_UNAVAILABLE => "目标未能启动 SFTP v3，请检查远端文件子系统和访问权限。".into(),
            gh_protocol::E_SSH_DISCONNECTED => "SSH 连接已中断，请刷新确认操作结果。".into(),
            gh_protocol::E_SSH_REMOTE_FAILED => "目标拒绝打开 SSH 文件通道，请检查权限或稍后重试。".into(),
            _ => result.error,
        };
        return Err(ApiError::conflict(message));
    }
    result
        .data
        .and_then(|data| serde_json::from_str(data.get()).ok())
        .ok_or_else(|| ApiError::internal("设备文件响应无效。"))
}
