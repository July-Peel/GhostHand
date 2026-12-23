//! RDP 一次性票据签发、单次兑现、操作结果追踪与连续鉴权失败锁定实现（对齐 H02.2）。

use std::time::Duration;

use gh_protocol::{
    new_id, new_token, now_unix_ms, token_hash, DesktopRequest, MessageType,
};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use subtle::ConstantTimeEq;

use crate::agents::rdp_models::{RdpOperationManager, RdpTicketRecord, RedeemedRdpCredential};
use crate::http::errors::ApiError;
use crate::http::session::AppState;

struct OperationGuard<'a>(&'a RdpOperationManager,&'a str);
impl Drop for OperationGuard<'_>{
    fn drop(&mut self){
        self.0.finish_operation(self.1,"cancelled","操作等待已取消。".to_owned());
    }
}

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
        conn_gen:u64,config_version:Option<i64>,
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
                kind,conn_gen,config_version,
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
            || rec.state!="accepted" || now >= rec.expires_at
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
        rec.ticket_hash.clear();
        rec.redeemed = true;
        rec.state = "running".into();
        Ok(())
    }

    /// 更新指定 RDP 操作的最终状态与详情摘要。
    pub fn finish_operation(&self, operation_id: &str, state: &str, detail: String) {
        let mut map = self.records.write().expect("rdp records lock");
        if let Some(rec) = map.get_mut(operation_id) {
            if !matches!(rec.state.as_str(),"accepted"|"running") || !matches!(state,"failed"|"succeeded"|"unknown"|"cancelled"|"expired"){return;}
            rec.ticket_hash.clear();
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

    /// 缓存指定设备最近一次脱敏后的 RDP 环境检测报告。
    pub fn set_preflight(&self, device_id: &str, report: Value) {
        self.preflights
            .write()
            .expect("rdp preflights lock")
            .insert(device_id.to_owned(), report);
    }

    /// 读取指定设备缓存的最近一次 RDP 环境检测报告。
    pub fn get_preflight(&self, device_id: &str) -> Option<Value> {
        self.preflights
            .read()
            .expect("rdp preflights lock")
            .get(device_id)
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

    let rec=state.rdp_ops.get(operation_id).ok_or_else(||ApiError::gone("E_RDP_TICKET_EXPIRED"))?;
    let generation=rec.conn_gen;
    let version=rec.config_version;
    let dev = device_id.to_owned();
    let row: Option<(String, String, Vec<u8>, i64, i64)> = state
        .stores
        .main
        .read(move |conn| {
            conn.query_row(
                "SELECT username, domain, password_sealed, rdp_port, suspended
                 FROM device_rdp_credentials r JOIN devices d ON d.id=r.device_id
                 JOIN device_credentials c ON c.device_id=d.id
                 WHERE d.id=?1 AND d.conn_gen=?2 AND r.updated_at=?3 AND c.revoked_at IS NULL
                 AND d.is_demo=0 AND d.platform='windows' AND d.conn_state IN ('online','unstable')",
                params![dev,generation,version],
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

    if !(1..=65535).contains(&rdp_port) || !state.hub.get_peer(device_id).is_some_and(|p|p.conn_gen==generation)
        || !state.rdp_ops.get(operation_id).is_some_and(|op|op.state=="running" && now_unix_ms()<op.expires_at){
        return Err(ApiError::gone("E_RDP_TICKET_EXPIRED"));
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

    if !matches!(kind, MessageType::RdpUnlock|MessageType::RdpLock|MessageType::RdpPreflight){
        return Err(ApiError::bad_request("无效的 RDP 操作。"));
    }
    let generation=peer.conn_gen;
    let dev_check = device_id.to_owned();
    let cfg_row: Option<(i64, i64,Option<i64>)> = state
        .stores
        .main
        .read(move |conn| {
            conn.query_row(
                "SELECT COALESCE(r.rdp_port,3389),COALESCE(r.suspended,0),r.updated_at FROM devices d
                 JOIN device_credentials c ON c.device_id=d.id LEFT JOIN device_rdp_credentials r ON r.device_id=d.id
                 WHERE d.id=?1 AND d.conn_gen=?2 AND c.revoked_at IS NULL AND d.platform='windows'
                 AND d.is_demo=0 AND d.conn_state IN ('online','unstable')",
                params![dev_check,generation],
                |r| Ok((r.get(0)?, r.get(1)?,r.get(2)?)),
            )
            .optional()
        })
        .await?;

    let Some((port,suspended,version))=cfg_row else{return Err(ApiError::conflict("目标设备或连接已失效。"));};
    if !(1..=65535).contains(&port){return Err(ApiError::bad_request("无效的 RDP 端口。"));}
    if kind==MessageType::RdpUnlock && (suspended!=0 || version.is_none()){
        return Err(ApiError::conflict("RDP 凭据未配置或已暂停使用。"));
    }
    let (op_id, raw_ticket, expires_at) = state.rdp_ops.issue_operation(device_id, kind.clone(),generation,version);
    let _guard=OperationGuard(&state.rdp_ops,&op_id);
    let (_slot,rx)=peer.desktop_queries.register(generation,&op_id,kind.clone())
        .ok_or_else(||ApiError::conflict("该设备已有进行中的 RDP 操作。"))?;
    let rdp_port=port as i32;
    let req = DesktopRequest {
        operation_id: op_id.clone(),
        ticket: raw_ticket,
        port: rdp_port,
        session_id: 0,
        expires_at,
    };
    let timeout_secs = match kind {
        MessageType::RdpUnlock => 80,
        MessageType::RdpPreflight => 30,
        _ => 15,
    };
    let waited = tokio::time::timeout(Duration::from_secs(timeout_secs),async {
        peer.send_zero_seq(kind.clone(),&req).await.map_err(|_|"failed")?;
        rx.await.map_err(|_|"unknown")
    }).await;
    let (final_state, ok, detail_val, auth_failed, public_code) = match waited {
        Ok(Ok(res)) if state.hub.get_peer(device_id).is_some_and(|p|p.conn_gen==generation)
            && res.detail.as_ref().is_some_and(|v|v.get().len()<=16384) => {
            let detail_val = res
                .detail
                .as_deref()
                .and_then(|r| serde_json::from_str::<Value>(r.get()).ok())
                .unwrap_or_else(|| json!({}));
            let ok=res.ok && res.code.is_none() && detail_val["ok"]==true
                && detail_val["error"].as_str().unwrap_or_default().is_empty()
                && (kind!=MessageType::RdpUnlock || state.rdp_ops.get(&op_id).is_some_and(|op|op.redeemed));
            let auth_failed=!ok && (matches!(res.code,Some(gh_protocol::ErrorCode::RdpAuthFailed|gh_protocol::ErrorCode::RdpAccountLocked))
                || matches!(detail_val["code"].as_str(),Some("E_RDP_AUTH_FAILED"|"E_RDP_ACCOUNT_LOCKED")));
            let code_val = res.code.as_ref().and_then(|c| serde_json::to_value(c).ok())
                .or_else(|| detail_val.get("code").filter(|v| v.is_string()).cloned());
            // Never persist raw helper diagnostics, SIDs, credentials or command lines.
            let mut public=json!({"ok":ok,"code":code_val});
            for key in ["preflight_ok","rdp_enabled","supported","rdp_supported","service_mode","service_capable",
                "interactive_capable","service_running","termservice_running","firewall_ok","nla_required",
                "blank_password_restricted","single_session_per_user","single_session","port_reachable",
                "client_available","certificate_available"]{
                if let Some(value)=detail_val[key].as_bool(){public[key]=json!(value);}
            }
            for key in ["edition", "os_version"] {
                if let Some(value) = detail_val[key].as_str() {
                    public[key] = json!(value.chars().take(120).collect::<String>());
                }
            }
            if let Some(v) = detail_val.get("firewall_rdp_inbound_open") {
                if v.is_boolean() || v.is_null() {
                    public["firewall_rdp_inbound_open"] = v.clone();
                }
            }
            for key in ["sleep_ac_minutes", "sleep_dc_minutes"] {
                if let Some(v) = detail_val.get(key) {
                    if v.is_i64() || v.is_null() {
                        public[key] = v.clone();
                    }
                }
            }
            if let Some(cs) = detail_val.get("console_session").and_then(Value::as_object) {
                let cs_id = cs.get("id").and_then(Value::as_u64).unwrap_or(0);
                let cs_state = cs.get("state").and_then(Value::as_str).unwrap_or("unknown");
                let cs_user = cs.get("username").and_then(Value::as_str).unwrap_or("");
                public["console_session"] = json!({
                    "id": cs_id,
                    "state": cs_state,
                    "username": cs_user.chars().take(80).collect::<String>(),
                });
            }
            if !ok {public["error"]=json!(if auth_failed {"RDP 身份验证失败"} else {"RDP 操作未成功"});}
            (if ok {"succeeded"} else {"failed"},ok,public,auth_failed,code_val)
        }
        Ok(Err("failed"))=>("failed",false,json!({"error":"指令发送失败"}),false,Some(json!("E_RDP_CONNECTION"))),
        Ok(_)=>("unknown",false,json!({"error":"连接已变更或操作回执无效"}),false,Some(json!("E_RDP_CONNECTION"))),
        Err(_) => (
            "expired",
            false,
            json!({ "error": "等待设备返回 RDP 执行结果超时" }),
            false,
            Some(json!("E_RDP_TIMEOUT")),
        ),
    };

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
    let current = state.stores.main.write(move |tx| {
            let current=tx.query_row("SELECT EXISTS(SELECT 1 FROM devices d JOIN device_credentials c ON c.device_id=d.id
                LEFT JOIN device_rdp_credentials r ON r.device_id=d.id
                WHERE d.id=?1 AND d.conn_gen=?2 AND d.is_demo=0 AND c.revoked_at IS NULL AND r.updated_at IS ?3)",
                params![dev_db,generation,version],|r|r.get::<_,bool>(0))?;
            if current && is_unlock {
                tx.execute("UPDATE device_rdp_credentials SET last_result=?1,
                    auth_fail_count=CASE WHEN ?2 THEN 0 WHEN ?3 THEN auth_fail_count+1 ELSE auth_fail_count END,
                    suspended=CASE WHEN ?3 AND auth_fail_count+1>=2 THEN 1 ELSE suspended END,
                    updated_at=MAX(updated_at+1,?4)
                    WHERE device_id=?5 AND updated_at=?6",
                    params![final_state,ok,auth_failed,now,dev_db,version])?;
            } else if current {
                tx.execute("UPDATE device_rdp_credentials SET last_result=?1 WHERE device_id=?2 AND updated_at=?3",
                    params![final_state,dev_db,version])?;
            }
            tx.execute(
                "INSERT INTO audit_logs(user_id, device_id, action, detail_json, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    user_id,
                    dev_db,
                    action_name,
                    json!({ "operation_id": op_audit, "state": if current {final_state}else{"unknown"}, "ok": current && ok }).to_string(),
                    now
                ],
            )?;
            crate::workbench::events::record_change_in_tx(tx, &dev_db)?;
            Ok(current)
        })
        .await?;
    if !current {
        state.rdp_ops.finish_operation(&op_id,"unknown","连接或凭据已变更".into());
        return Err(ApiError::conflict("连接或凭据已变更，旧操作结果已丢弃。"));
    }
    state.rdp_ops.finish_operation(&op_id,final_state,detail_val.to_string());
    let response = json!({
        "operation_id": op_id,
        "kind": action_name,
        "state": final_state,
        "ok": ok,
        "code": public_code,
        "detail": detail_val,
    });
    if kind == MessageType::RdpPreflight {
        state.rdp_ops.set_preflight(device_id, response.clone());
    }
    state.events.device_changed(device_id.to_owned());

    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 校验 RDP 一次性票据签发、单次兑现、重放拒绝与跨设备绑定隔离（H02.2）。
    #[test]
    fn rdp_one_time_ticket_enforces_single_use_and_device_binding() {
        let mgr = RdpOperationManager::new();
        let (op_id, raw_ticket, _exp) = mgr.issue_operation("DEV_A_00000000000000000001", MessageType::RdpUnlock,1,Some(1));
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
