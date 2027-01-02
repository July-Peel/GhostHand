//! Interactive Android SMS viewing and read-state relay.
//! Never persisted on the server, never replayed in the outbox, and never exposed to MCP.

use std::time::Duration;

use axum::{
    extract::{Path, State},
    Json,
};
use gh_protocol::{new_id, now_unix_ms, MessageType, SmsCall, SmsRequest};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

use crate::agents::peer::{ConnectedPeer, ReplySource};
use crate::http::{ApiError, AppState, AuthSession};

pub(super) async fn sms(
    AuthSession(auth_session): AuthSession,
    State(state): State<AppState>,
    Path(device): Path<String>,
    Json(req): Json<SmsRequest>,
) -> Result<Json<Value>, ApiError> {
    req.validate().map_err(ApiError::bad_request)?;

    let key = device.clone();
    let generation: u64 = state
        .stores
        .main
        .read(move |db| {
            db.query_row(
                "SELECT d.conn_gen
                 FROM devices d
                 JOIN device_credentials c ON c.device_id = d.id
                 LEFT JOIN device_ssh_credentials s ON s.device_id = d.id
                 WHERE d.id = ?1
                   AND d.is_demo = 0
                   AND d.platform = 'android'
                   AND c.revoked_at IS NULL
                   AND s.device_id IS NULL",
                [key],
                |r| r.get(0),
            )
            .optional()
        })
        .await?
        .ok_or_else(|| ApiError::forbidden("仅在线且未吊销的 Android 设备支持查看短信。"))?;

    let audit_detail = match &req {
        SmsRequest::SetRead { ids, read } => Some((
            "sms.set_read",
            json!({ "read": read, "count": ids.len() }),
        )),
        SmsRequest::List { .. } => None,
    };

    let peer = state
        .hub
        .get_peer(&device)
        .filter(|p| p.conn_gen == generation)
        .ok_or_else(|| ApiError::conflict("设备当前离线，无法读取实时短信。"))?;

    let output = tokio::time::timeout(Duration::from_secs(30), forward(peer, req))
        .await
        .map_err(|_| ApiError::service_unavailable("短信请求超时，请稍后重试。"))??;

    if let Some((action, detail)) = audit_detail {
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

async fn forward(peer: ConnectedPeer, request: SmsRequest) -> Result<Value, ApiError> {
    if !peer.sms_operations {
        return Err(ApiError::conflict(
            "请先升级该 Android 设备的 Agent Core 以支持短信查看。",
        ));
    }
    let id = new_id();
    let reply = peer
        .register_scoped_pending(id.clone(), None, ReplySource::Sms)
        .map_err(ApiError::conflict)?;
    peer.send_zero_seq(MessageType::SmsRequest, &SmsCall { id, request })
        .await
        .map_err(ApiError::conflict)?;
    let result = reply
        .await
        .map_err(|_| ApiError::conflict("设备连接已断开，请刷新确认状态。"))?;
    if !result.error.is_empty() {
        return Err(ApiError::conflict(result.error));
    }
    result
        .data
        .and_then(|data| serde_json::from_str(data.get()).ok())
        .ok_or_else(|| ApiError::internal("设备短信响应无效。"))
}
