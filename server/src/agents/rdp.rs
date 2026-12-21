//! RDP 一次性票据签发、单次兑现、操作结果追踪与连续鉴权失败锁定实现（对齐 H02.2）。

use std::time::Duration;

use gh_protocol::{
    new_id, new_token, now_unix_ms, token_hash, DesktopRequest, DesktopResult, MessageType,
};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use subtle::ConstantTimeEq;

use crate::agents::rdp_models::{RdpOperationManager, RdpTicketRecord, RedeemedRdpCredential};
use crate::http::errors::ApiError;
use crate::http::session::AppState;

impl RdpOperationManager {
    /// 创建新的 RDP 票据与操作状态管理器实例。
    pub fn new() -> Self {
        Self::default()
    }

    /// 签发一条 RDP 操作记录；若为 `RdpUnlock` 则额外生成高熵一次性票据并仅保存哈希。
    pub fn issue_operation(
        &self,
        device_id: &str,
        kind: MessageType,
    ) -> (String, String, i64) {
        let now = now_unix_ms();
        let ttl_ms = match kind {
            MessageType::RdpUnlock => 45_000,
            MessageType::RdpPreflight => 30_000,
            _ => 15_000,
        };
        let expires_at = now + ttl_ms;
        let op_id = new_id();
        let (raw_ticket, ticket_hash) = if kind == MessageType::RdpUnlock {
            let raw = new_token();
            let digest = token_hash(&raw).unwrap_or_default();
            (raw, digest)
        } else {
            (String::new(), String::new())
        };

        let mut map = self.records.write().expect("rdp records lock");
        // 清理已过期超过 10 分钟的旧记录，防止内存无限增长。
        map.retain(|_, rec| now - rec.expires_at < 600_000);
        map.insert(
            op_id.clone(),
            RdpTicketRecord {
                operation_id: op_id.clone(),
                device_id: device_id.to_owned(),
                kind,
                ticket_hash,
                expires_at,
                redeemed: false,
                state: "accepted".into(),
                detail: String::new(),
            },
        );
        (op_id, raw_ticket, expires_at)
    }

    /// 原子校验并消耗一次性 RDP 凭据票据（校验操作 ID、设备绑定、未过期、未消费及哈希匹配）。
    pub fn consume_ticket(
        &self,
        operation_id: &str,
        device_id: &str,
        raw_ticket: &str,
    ) -> Result<(), &'static str> {
        let now = now_unix_ms();
        let provided_hash = token_hash(raw_ticket).map_err(|_| "E_RDP_TICKET_EXPIRED")?;
        let mut map = self.records.write().expect("rdp records lock");
        let Some(rec) = map.get_mut(operation_id) else {
            return Err("E_RDP_TICKET_EXPIRED");
        };
        if rec.device_id != device_id
            || rec.kind != MessageType::RdpUnlock
            || rec.ticket_hash.is_empty()
            || rec.redeemed
            || now > rec.expires_at
        {
            return Err("E_RDP_TICKET_EXPIRED");
        }
        if rec
            .ticket_hash
            .as_bytes()
            .ct_eq(provided_hash.as_bytes())
            .unwrap_u8()
            != 1
        {
            return Err("E_RDP_TICKET_EXPIRED");
        }
        rec.redeemed = true;
        rec.state = "running".into();
        Ok(())
    }

    /// 更新指定 RDP 操作的最终状态与详情摘要。
    pub fn finish_operation(&self, operation_id: &str, state: &str, detail: String) {
        let mut map = self.records.write().expect("rdp records lock");
        if let Some(rec) = map.get_mut(operation_id) {
            rec.state = state.to_owned();
            rec.detail = detail;
        }
    }

    /// 查询指定 RDP 操作的当前快照记录。
    pub fn get(&self, operation_id: &str) -> Option<RdpTicketRecord> {
        self.records
            .read()
            .expect("rdp records lock")
            .get(operation_id)
            .cloned()
    }
}

/// 节点凭设备身份与一次性 Bearer 票据换取明文 RDP 凭据（严格校验单次消费、设备绑定与未锁定状态）。
pub async fn redeem_rdp_credential(
    state: &AppState,
    operation_id: &str,
    device_id: &str,
    raw_ticket: &str,
) -> Result<RedeemedRdpCredential, ApiError> {
    if operation_id.len() != 26 {
        return Err(ApiError::bad_request("无效的 RDP 操作 ID。"));
    }
    state
        .rdp_ops
        .consume_ticket(operation_id, device_id, raw_ticket)
        .map_err(ApiError::gone)?;

    let dev = device_id.to_owned();
    let row: Option<(String, String, Vec<u8>, i64, i64)> = state
        .stores
        .main
        .read(move |conn| {
            conn.query_row(
                "SELECT username, domain, password_sealed, rdp_port, suspended
                 FROM device_rdp_credentials WHERE device_id = ?1",
                params![dev],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()
        })
        .await?;

    let Some((username, domain, sealed, rdp_port, suspended)) = row else {
        return Err(ApiError::gone("E_RDP_TICKET_EXPIRED"));
    };
    if suspended != 0 {
        return Err(ApiError::forbidden("该设备 RDP 自动解锁已因连续认证失败锁定。"));
    }

    let aad = format!("device-rdp-v1:{device_id}");
    let plain = state
        .cipher
        .open(aad.as_bytes(), &sealed)
        .map_err(|_| ApiError::internal("RDP 凭据解密失败。"))?;
    let password = String::from_utf8(plain).map_err(|_| ApiError::internal("RDP 凭据格式无效。"))?;

    Ok(RedeemedRdpCredential {
        username,
        domain,
        password,
        rdp_port: rdp_port as u16,
    })
}

/// 下发 RDP 预检/解锁/锁屏请求，注册回执监听并等待节点返回真实 `DesktopResult`，同时维护失败锁定计数与审计日志。
pub async fn dispatch_rdp_operation(
    state: &AppState,
    device_id: &str,
    kind: MessageType,
    user_id: i64,
) -> Result<Value, ApiError> {
    let Some(peer) = state.hub.get_peer(device_id) else {
        return Err(ApiError::unprocessable("目标设备离线，无法执行 RDP 操作。"));
    };

    let dev_check = device_id.to_owned();
    let cfg_row: Option<(i64, i64)> = state
        .stores
        .main
        .read(move |conn| {
            conn.query_row(
                "SELECT rdp_port, suspended FROM device_rdp_credentials WHERE device_id = ?1",
                params![dev_check],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
        })
        .await?;

    let rdp_port = match cfg_row {
        Some((_, suspended)) if suspended != 0 && kind == MessageType::RdpUnlock => {
            return Err(ApiError::conflict(
                "该设备因连续认证失败已暂停 RDP 解锁，请更新凭据后再试。",
            ));
        }
        Some((port, _)) => port as i32,
        None if kind == MessageType::RdpUnlock => {
            return Err(ApiError::unprocessable("请先配置该设备的 RDP 登录凭据。"));
        }
        None => 3389,
    };

    let (op_id, raw_ticket, expires_at) = state.rdp_ops.issue_operation(device_id, kind.clone());
    let (tx, rx) = tokio::sync::oneshot::channel::<DesktopResult>();
    peer.rdp_pending.lock().await.insert(op_id.clone(), tx);

    let req = DesktopRequest {
        operation_id: op_id.clone(),
        ticket: raw_ticket,
        port: rdp_port,
        session_id: 0,
        expires_at,
    };
    if peer.send_zero_seq(kind.clone(), &req).await.is_err() {
        peer.rdp_pending.lock().await.remove(&op_id);
        state
            .rdp_ops
            .finish_operation(&op_id, "failed", "指令发送失败".into());
        return Err(ApiError::service_unavailable("RDP 指令下发失败。"));
    }

    let timeout_secs = match kind {
        MessageType::RdpUnlock => 80,
        MessageType::RdpPreflight => 30,
        _ => 15,
    };
    let waited = tokio::time::timeout(Duration::from_secs(timeout_secs), rx).await;
    peer.rdp_pending.lock().await.remove(&op_id);

    let (final_state, ok, detail_val, auth_failed) = match waited {
        Ok(Ok(res)) => {
            let detail_val = res
                .detail
                .as_deref()
                .and_then(|r| serde_json::from_str::<Value>(r.get()).ok())
                .unwrap_or_else(|| json!({}));
            let err_text = detail_val
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase();
            let auth_failed = !res.ok
                && (err_text.contains("auth")
                    || err_text.contains("logon")
                    || err_text.contains("password")
                    || err_text.contains("credential"));
            (
                if res.ok { "succeeded" } else { "failed" },
                res.ok,
                detail_val,
                auth_failed,
            )
        }
        Ok(Err(_)) => (
            "unknown",
            false,
            json!({ "error": "设备在 RDP 操作期间断开连接" }),
            false,
        ),
        Err(_) => (
            "expired",
            false,
            json!({ "error": "等待设备返回 RDP 执行结果超时" }),
            false,
        ),
    };

    let detail_str = detail_val.to_string();
    state
        .rdp_ops
        .finish_operation(&op_id, final_state, detail_str.clone());

    // 更新数据库 `last_result`、连续认证失败锁定计数（>=2 自动挂起）及审计日志。
    let dev_db = device_id.to_owned();
    let op_audit = op_id.clone();
    let action_name = match kind {
        MessageType::RdpPreflight => "rdp.preflight",
        MessageType::RdpUnlock => "rdp.unlock",
        _ => "rdp.lock",
    };
    let now = now_unix_ms();
    let is_unlock = kind == MessageType::RdpUnlock;
    let _ = state
        .stores
        .main
        .write(move |tx| {
            if is_unlock {
                if ok {
                    tx.execute(
                        "UPDATE device_rdp_credentials
                         SET auth_fail_count = 0, suspended = 0, last_result = ?1, updated_at = ?2
                         WHERE device_id = ?3",
                        params![final_state, now, dev_db],
                    )?;
                } else if auth_failed {
                    tx.execute(
                        "UPDATE device_rdp_credentials
                         SET auth_fail_count = auth_fail_count + 1,
                             suspended = CASE WHEN auth_fail_count + 1 >= 2 THEN 1 ELSE suspended END,
                             last_result = ?1, updated_at = ?2
                         WHERE device_id = ?3",
                        params![detail_str, now, dev_db],
                    )?;
                } else {
                    tx.execute(
                        "UPDATE device_rdp_credentials SET last_result = ?1, updated_at = ?2 WHERE device_id = ?3",
                        params![detail_str, now, dev_db],
                    )?;
                }
            } else {
                tx.execute(
                    "UPDATE device_rdp_credentials SET last_result = ?1, updated_at = ?2 WHERE device_id = ?3",
                    params![final_state, now, dev_db],
                )?;
            }
            tx.execute(
                "INSERT INTO audit_logs(user_id, device_id, action, detail_json, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    user_id,
                    dev_db,
                    action_name,
                    json!({ "operation_id": op_audit, "state": final_state, "ok": ok }).to_string(),
                    now
                ],
            )?;
            crate::workbench::events::record_change_in_tx(tx, &dev_db)?;
            Ok(())
        })
        .await;

    state.events.device_changed(device_id.to_owned());

    Ok(json!({
        "operation_id": op_id,
        "state": final_state,
        "ok": ok,
        "detail": detail_val,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 校验 RDP 一次性票据签发、单次兑现、重放拒绝与跨设备绑定隔离（H02.2）。
    #[test]
    fn rdp_one_time_ticket_enforces_single_use_and_device_binding() {
        let mgr = RdpOperationManager::new();
        let (op_id, raw_ticket, _exp) = mgr.issue_operation("DEV_A_00000000000000000001", MessageType::RdpUnlock);
        assert!(!raw_ticket.is_empty());

        // 错误设备或错误票据必须被拒。
        assert_eq!(
            mgr.consume_ticket(&op_id, "DEV_B_00000000000000000002", &raw_ticket),
            Err("E_RDP_TICKET_EXPIRED")
        );
        assert_eq!(
            mgr.consume_ticket(&op_id, "DEV_A_00000000000000000001", "wrong-ticket"),
            Err("E_RDP_TICKET_EXPIRED")
        );

        // 首次合法兑现成功，随后重放必须返回 410 错误码。
        assert!(mgr
            .consume_ticket(&op_id, "DEV_A_00000000000000000001", &raw_ticket)
            .is_ok());
        assert_eq!(
            mgr.consume_ticket(&op_id, "DEV_A_00000000000000000001", &raw_ticket),
            Err("E_RDP_TICKET_EXPIRED")
        );
    }
}
