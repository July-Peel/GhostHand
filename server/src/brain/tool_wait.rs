//! 同设备 AI 工具调用。接收、执行和回传分别计时，均受任务有效期约束。
use std::time::Duration;

use gh_protocol::{now_unix_ms, MCPResult};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

use crate::http::session::AppState;
use crate::workbench::{events::record_change_in_tx, models::BrainTaskRecord, reports::settle_tool_event};

const QUEUE_MS: i64 = 75_000;
const RECEIPT_MS: i64 = 15_000;
const MAX_GRACE_MS: i64 = 45_000;

struct Snapshot {
    result: Option<String>,
    phase: String,
    queued_at: i64,
    elapsed: i64,
    expires_at: i64,
    received: bool,
    state: String,
}

fn snapshot(conn: &Connection, task: &str, call: &str, seq: u64) -> rusqlite::Result<Option<Snapshot>> {
    conn.query_row(
        "SELECT b.result_json,e.status,e.created_at,e.elapsed_ms,t.expires_at,d.controller_ack>=?3,t.state
         FROM brain_calls b JOIN tasks t ON t.id=b.task_id JOIN devices d ON d.id=t.device_id
         JOIN task_events e ON e.task_id=t.id AND e.step_key='tool:'||b.id
         WHERE b.id=?1 AND b.task_id=?2
           AND EXISTS(SELECT 1 FROM device_credentials WHERE device_id=d.id AND revoked_at IS NULL)",
        params![call,task,seq],
        |r| Ok(Snapshot {
            result: r.get(0)?, phase: r.get(1)?, queued_at: r.get(2)?, elapsed: r.get(3)?,
            expires_at: r.get(4)?, received: r.get(5)?, state: r.get(6)?,
        }),
    ).optional()
}

pub(super) async fn wait_for_call(
    state: &AppState,
    task: &BrainTaskRecord,
    call_id: String,
    seq: u64,
    budget_secs: u64,
) -> String {
    let mut changes = state.stores.main.subscribe_changes();
    let mut started = None;
    let mut db_errors = 0;
    loop {
        let tid = task.id.clone();
        let cid = call_id.clone();
        let row = state.stores.main.read(move |conn| snapshot(conn, &tid, &cid, seq)).await;
        let now = now_unix_ms();
        let row = match row {
            Ok(Some(row)) if row.expires_at > now && row.state == "running" => row,
            Ok(Some(row)) if row.expires_at > now && row.state == "paused" => {
                tokio::time::sleep(Duration::from_millis(350)).await;
                continue;
            }
            Ok(_) => return json!({"error":"任务已停止或过期。"}).to_string(),
            Err(err) => {
                tracing::warn!(error=%err, call_id=%call_id, "could not read tool status");
                db_errors += 1;
                if db_errors >= 3 {
                    return storage_error();
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
                continue;
            }
        };
        db_errors = 0;
        if let Some(raw) = row.result.as_deref() {
            return tool_output(raw);
        }
        let ack_only = row.phase == "queued" && row.received;
        let last_signal = row.queued_at.saturating_add(row.elapsed);
        let deadline = if row.phase == "queued" && !row.received {
            row.queued_at + QUEUE_MS
        } else {
            // ACK 只启动一次计时。只有带有本次 call_id 的心跳才会改变 elapsed。
            let first = *started.get_or_insert(if ack_only { now } else { last_signal.min(now) });
            let nominal = first + budget_secs as i64 * 1000;
            let hard_limit = nominal + MAX_GRACE_MS;
            if row.phase == "returning" {
                (last_signal + RECEIPT_MS).min(hard_limit)
            } else {
                (nominal + RECEIPT_MS).max(last_signal + MAX_GRACE_MS).min(hard_limit)
            }
        }.min(row.expires_at);

        if ack_only || now >= deadline {
            let tid = task.id.clone();
            let dev = task.device_id.clone();
            let cid = call_id.clone();
            let settled = state.stores.main.write(move |tx| {
                // 心跳、回执和超时共用写事务。读快照后有任何进展就重新计算。
                let Some(latest) = snapshot(tx, &tid, &cid, seq)? else { return Ok(None) };
                if let Some(raw) = latest.result {
                    return Ok(Some(raw));
                }
                let now = now_unix_ms();
                if latest.state != "running" || now >= latest.expires_at
                    || latest.phase != row.phase || latest.elapsed != row.elapsed
                    || latest.received != row.received
                {
                    return Ok(None);
                }
                if ack_only {
                    tx.execute(
                        "UPDATE task_events SET status='running',detail='节点已接收，等待执行结果'
                         WHERE task_id=?1 AND step_key='tool:'||?2 AND status='queued'",
                        params![tid,cid],
                    )?;
                    record_change_in_tx(tx, &dev)?;
                    return Ok(None);
                }
                let detail = match latest.phase.as_str() {
                    "queued" => "等待节点接收超时，执行结果待核实",
                    "returning" => "节点已结束执行，等待结果回传超时",
                    _ => "等待节点执行结果超时，执行结果待核实",
                };
                // 未确认的命令不能在重连后重放。保留可靠序号，撤销该任务的设备分配。
                let withdrawn = tx.execute(
                    "UPDATE outbox SET envelope_json=json_set(envelope_json,'$.type','mcp.task_finish',
                        '$.payload',json_object('task_id',?1)) WHERE device_id=?2 AND seq=?3
                        AND json_extract(envelope_json,'$.type')='mcp.tool_call'
                        AND json_extract(envelope_json,'$.payload.call_id')=?4",
                    params![tid,dev,seq,cid],
                )? > 0;
                let raw = json!({
                    "task_id":tid,"call_id":cid,"error":"E_TIMEOUT",
                    "data":{"phase":latest.phase,"detail":detail,"assignment_closed":withdrawn}
                }).to_string();
                tx.execute(
                    "UPDATE brain_calls SET result_json=?1 WHERE id=?2 AND task_id=?3 AND result_json IS NULL",
                    params![raw,cid,tid],
                )?;
                tx.execute("DELETE FROM screenshot_tickets WHERE task_id=?1 AND upload_id=?2", params![tid,cid])?;
                settle_tool_event(tx, &tid, &cid, "unknown", detail, now)?;
                record_change_in_tx(tx, &dev)?;
                Ok(Some(raw))
            }).await;
            match settled {
                Ok(raw) => {
                    state.events.device_changed(task.device_id.clone());
                    if let Some(raw) = raw {
                        state.hub.wake_outbox(&task.device_id);
                        return tool_output(&raw);
                    }
                    continue;
                }
                Err(err) => {
                    tracing::error!(error=%err, call_id=%call_id, "could not settle tool call");
                    return storage_error();
                }
            }
        }
        let wait = Duration::from_millis((deadline - now).min(2000) as u64);
        tokio::select! {
            _ = changes.recv() => tokio::time::sleep(Duration::from_millis(50)).await,
            _ = tokio::time::sleep(wait) => {}
        }
    }
}

fn storage_error() -> String {
    json!({"error":"无法读写工具回执，执行结果待核实。","outcome_unknown":true,"assignment_closed":true}).to_string()
}

fn tool_output(raw: &str) -> String {
    let Ok(result) = serde_json::from_str::<MCPResult>(raw) else {
        return json!({"error":"工具回执格式无效。","outcome_unknown":true}).to_string();
    };
    if matches!(result.error.as_str(), "E_TIMEOUT" | "E_EXTERNAL_UNKNOWN") {
        let info = result.data.as_deref().and_then(|d| serde_json::from_str::<Value>(d.get()).ok())
            .unwrap_or(Value::Null);
        return json!({
            "error":result.error, "timed_out":result.error=="E_TIMEOUT", "outcome_unknown":true,
            "phase":info["phase"].as_str().unwrap_or("running"),
            "detail":info["detail"].as_str().unwrap_or("执行结果待核实，可能已部分执行。"),
            "assignment_closed":info["assignment_closed"]==true
        }).to_string();
    }
    if !result.error.is_empty() {
        return json!({"error": result.error}).to_string();
    }
    if let Some(data) = result.data {
        if let Ok(mut value) = serde_json::from_str::<Value>(data.get()) {
            if !result.attachment_id.is_empty() {
                if !value.is_object() {
                    value = json!({});
                }
                if let Some(obj) = value.as_object_mut() {
                    for key in ["jpeg", "image_base64", "jpeg_base64", "blob"] {
                        obj.remove(key);
                    }
                }
                value["attachment_id"] = json!(result.attachment_id);
                return value.to_string();
            }
            if value.is_null() {
                return json!({"error":"工具未返回有效数据。","outcome_unknown":true}).to_string();
            }
            if value["timed_out"] == true {
                value["error"] = json!("E_TIMEOUT");
                value["outcome_unknown"] = json!(true);
                value["phase"] = json!("running");
                return value.to_string();
            }
        }
        return data.get().to_owned();
    }
    if result.attachment_id.is_empty() {
        return json!({"error":"工具未返回数据或附件。","outcome_unknown":true}).to_string();
    }
    json!({"attachment_id": result.attachment_id}).to_string()
}
