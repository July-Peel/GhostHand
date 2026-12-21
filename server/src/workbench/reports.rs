//! 处理节点上报的任务、心跳、截图票据与 MCP 工具结果帧（对齐旧版 Go `workbench/task_reports.go`）。

use gh_protocol::{
    new_token, token_hash, Envelope, MCPResult, MessageType, TaskProgressPayload, TaskRef,
    TaskResultPayload, TaskState, TaskStatus,
};
use rand::RngCore;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

use crate::agents::outbox::enqueue_outbox_in_tx;
use crate::workbench::models::{ScreenshotRequestPayload, ScreenshotTicketPayload};

/// 生成严格符合旧版 Go `proto.TaskIDPattern`（`^t_[0-9a-f]{32}$`）的任务 ID。
pub fn new_task_id() -> String {
    let mut raw = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut raw);
    format!("t_{}", hex::encode(raw))
}

/// 在主库事务内将任务状态枚举转换为标准数据库文本。
pub fn task_state_to_str(state: TaskState) -> &'static str {
    match state {
        TaskState::Queued => "queued",
        TaskState::Dispatched => "dispatched",
        TaskState::Running => "running",
        TaskState::Paused => "paused",
        TaskState::WaitingUser => "waiting_user",
        TaskState::Cancelling => "cancelling",
        TaskState::Cancelled => "cancelled",
        TaskState::Expired => "expired",
        TaskState::Succeeded => "succeeded",
        TaskState::Failed => "failed",
        TaskState::Unknown => "unknown",
    }
}

/// 处理来自节点的任务回执、心跳、截图票据申请及 MCP 工具调用结果；返回值指示是否向 `outbox` 写入了新响应帧。
pub(crate) fn apply_agent_task_frame(
    tx: &rusqlite::Transaction<'_>,
    dev: &str,
    frame: &Envelope,
    now: i64,
) -> rusqlite::Result<bool> {
    let msg_type = &frame.msg_type;
    let raw_payload = frame.payload.get();
    let mut wrote_outbox = false;
    match msg_type {
        MessageType::TaskAccepted => {
            if let Ok(accepted) = serde_json::from_str::<TaskRef>(raw_payload) {
                let n = tx.execute(
                    "UPDATE tasks
                         SET state = 'running',
                             started_at = COALESCE(started_at, ?1),
                             last_heartbeat_at = ?1,
                             stalled = 0
                         WHERE id = ?2 AND device_id = ?3
                           AND state IN ('queued', 'dispatched')",
                    params![now, accepted.task_id, dev],
                )?;
                if n > 0 {
                    append_task_event_in_tx(
                        tx,
                        &accepted.task_id,
                        "accept",
                        "已接单",
                        "running",
                        "节点已开始执行任务",
                        0,
                        0,
                        now,
                    )?;
                }
            }
        }
        MessageType::TaskProgress => {
            if let Ok(prog) = serde_json::from_str::<TaskProgressPayload>(raw_payload) {
                let n = tx.execute(
                        "UPDATE tasks
                         SET state = CASE WHEN state IN ('queued','dispatched') THEN 'running' ELSE state END,
                             step_index = ?1,
                             step_total = CASE WHEN ?2 > 0 THEN ?2 ELSE step_total END,
                             step_name = ?3,
                             elapsed_ms = ?4,
                             last_heartbeat_at = ?5,
                             stalled = 0,
                             step_timeout_ms = CASE WHEN ?6 > 0 THEN ?6 ELSE step_timeout_ms END
                         WHERE id = ?7 AND device_id = ?8
                           AND state IN ('queued','dispatched','running','paused','waiting_user','cancelling')",
                        params![
                            prog.step_index,
                            prog.step_total,
                            prog.step_name,
                            prog.elapsed_ms,
                            now,
                            prog.timeout_ms,
                            prog.task_id,
                            dev,
                        ],
                    )?;
                if n > 0 {
                    append_task_event_in_tx(
                        tx,
                        &prog.task_id,
                        &prog.step_key,
                        &prog.step_name,
                        &prog.status,
                        &prog.detail,
                        prog.elapsed_ms,
                        prog.attempt,
                        now,
                    )?;
                }
            }
        }
        MessageType::TaskHeartbeat => {
            if let Ok(hb) = serde_json::from_str::<TaskStatus>(raw_payload) {
                let stalled = tx
                    .query_row(
                        "SELECT stalled FROM tasks WHERE id=?1 AND device_id=?2",
                        params![hb.task_id, dev],
                        |r| r.get::<_, bool>(0),
                    )
                    .optional()?
                    .unwrap_or(false);
                tx.execute(
                        "UPDATE tasks
                         SET last_heartbeat_at = ?1,
                             stalled = 0,
                             step_index = CASE WHEN ?2 > step_index THEN ?2 ELSE step_index END,
                             control = CASE WHEN ?5=0 AND (control='pause' AND ?6='paused' OR control='resume' AND ?6='running') THEN '' ELSE control END
                         WHERE id = ?3 AND device_id = ?4
                           AND state IN ('running','paused','waiting_user','cancelling')",
                        params![now,hb.step_index,hb.task_id,dev,hb.heartbeat_only,task_state_to_str(hb.state)],
                    )?;
                if hb.heartbeat_only && !stalled {
                    return Ok(false);
                }
            }
        }
        MessageType::TaskResult => {
            if let Ok(res) = serde_json::from_str::<TaskResultPayload>(raw_payload) {
                if !matches!(
                    res.state,
                    TaskState::Succeeded
                        | TaskState::Failed
                        | TaskState::Cancelled
                        | TaskState::Expired
                ) {
                    return Ok(false);
                }
                let final_state = task_state_to_str(res.state);
                let err_code = res
                    .error_code
                    .as_ref()
                    .and_then(|c| serde_json::to_value(c).ok())
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default();
                let cap_opt: Option<String> = tx
                    .query_row(
                        "SELECT capability FROM tasks WHERE id = ?1 AND device_id = ?2",
                        params![res.task_id, dev],
                        |r| r.get(0),
                    )
                    .optional()?;
                let n = tx.execute(
                        "UPDATE tasks
                         SET state = ?1,
                             error_code = ?2,
                             finished_at = COALESCE(finished_at, ?3),
                             last_heartbeat_at = ?3,
                             stalled = 0,
                             control = ''
                         WHERE id = ?4 AND device_id = ?5
                           AND state IN ('queued','dispatched','running','paused','waiting_user','cancelling')
                           AND (source='quick' OR (?1 IN ('failed','expired','cancelled') AND source='brain'))",
                        params![final_state, err_code, now, res.task_id, dev],
                    )?;
                if n > 0 {
                    tx.execute("UPDATE confirmations SET decision='cancelled',decided_at=?1 WHERE task_id=?2 AND decision='pending'",params![now,res.task_id])?;
                    let detail = if err_code.is_empty() {
                        format!("任务结束：{final_state}")
                    } else {
                        format!("任务结束：{final_state} ({err_code})")
                    };
                    append_task_event_in_tx(
                        tx,
                        &res.task_id,
                        "finish",
                        "任务完成",
                        final_state,
                        &detail,
                        0,
                        0,
                        now,
                    )?;
                    if let Some(cap) = cap_opt {
                        if res.state == TaskState::Succeeded {
                            publish_quick_task_result_card(
                                tx,
                                &dev,
                                &res.task_id,
                                &cap,
                                res.result.as_deref().map(|r| r.get()),
                                now,
                            )?;
                        }
                    }
                }
            }
        }
        MessageType::UploadRequest => {
            if let Ok(req) = serde_json::from_str::<ScreenshotRequestPayload>(raw_payload) {
                let active: bool = tx.query_row(
                    "SELECT EXISTS(
                                SELECT 1 FROM tasks
                                WHERE id = ?1 AND device_id = ?2
                                  AND state IN ('running','paused','waiting_user')
                             )",
                    params![req.task_id, dev],
                    |r| r.get::<_, i64>(0),
                )? != 0;
                if active {
                    let existing_att: Option<String> = tx
                        .query_row(
                            "SELECT id FROM attachments WHERE task_id = ?1 AND upload_id = ?2",
                            params![req.task_id, req.upload_id],
                            |r| r.get(0),
                        )
                        .optional()?;
                    let ticket_payload = if let Some(att_id) = existing_att {
                        ScreenshotTicketPayload {
                            task_id: req.task_id,
                            request_id: req.request_id,
                            token: String::new(),
                            expires_at: 0,
                            attachment_id: att_id,
                            upload_id: req.upload_id,
                        }
                    } else {
                        let raw_tok = new_token();
                        let tok_digest = token_hash(&raw_tok).unwrap_or_default();
                        let exp = now + 5 * 60 * 1000;
                        tx.execute(
                                "INSERT INTO screenshot_tickets(task_id, upload_id, token_hash, expires_at)
                                 VALUES (?1, ?2, ?3, ?4)
                                 ON CONFLICT(task_id, upload_id) DO UPDATE SET
                                    token_hash = excluded.token_hash,
                                    expires_at = excluded.expires_at",
                                params![req.task_id, req.upload_id, tok_digest, exp],
                            )?;
                        ScreenshotTicketPayload {
                            task_id: req.task_id,
                            request_id: req.request_id,
                            token: raw_tok,
                            expires_at: exp,
                            attachment_id: String::new(),
                            upload_id: req.upload_id,
                        }
                    };
                    enqueue_outbox_in_tx(tx, &dev, MessageType::UploadTicket, &ticket_payload)?;
                    wrote_outbox = true;
                }
            }
        }
        MessageType::McpToolResult => {
            if let Ok(res) = serde_json::from_str::<MCPResult>(raw_payload) {
                let stored = serde_json::to_string(&res).unwrap_or_else(|_| "{}".into());
                if tx.execute(
                    "UPDATE brain_calls SET result_json = ?1
                         WHERE id = ?2 AND task_id = ?3 AND result_json IS NULL
                           AND EXISTS(SELECT 1 FROM tasks WHERE id=?3 AND device_id=?4
                                AND state IN ('running','paused') AND expires_at>?5)",
                    params![stored, res.call_id, res.task_id, dev, now],
                )? == 0
                {
                    return Ok(false);
                }
                tx.execute(
                    "UPDATE tasks SET last_heartbeat_at = ?1, stalled = 0 WHERE id = ?2",
                    params![now, res.task_id],
                )?;
            }
        }
        _ => {}
    }
    crate::workbench::events::record_change_in_tx(tx, dev)?;
    Ok(wrote_outbox)
}

/// 向 `task_events` 表追加一条按 `seq` 递增的任务时间线事件。
#[allow(clippy::too_many_arguments)]
pub fn append_task_event_in_tx(
    tx: &rusqlite::Transaction<'_>,
    task_id: &str,
    step_key: &str,
    step_name: &str,
    status: &str,
    detail: &str,
    elapsed_ms: i64,
    attempt: i32,
    now: i64,
) -> Result<(), rusqlite::Error> {
    let next_seq: i64 = tx.query_row(
        "SELECT COALESCE(MAX(seq), 0) + 1 FROM task_events WHERE task_id = ?1",
        params![task_id],
        |r| r.get(0),
    )?;
    tx.execute(
        "INSERT INTO task_events(task_id, seq, step_key, step_name, status, detail, elapsed_ms, attempt, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            task_id,
            next_seq,
            step_key,
            step_name,
            status,
            detail,
            elapsed_ms,
            attempt,
            now
        ],
    )?;
    Ok(())
}

/// 将快捷指令（`device.info` / `device.battery` / `screen.capture`）的执行结果发布为聊天状态卡或媒体卡。
fn publish_quick_task_result_card(
    tx: &rusqlite::Transaction<'_>,
    device_id: &str,
    task_id: &str,
    capability: &str,
    raw_result: Option<&str>,
    now: i64,
) -> Result<(), rusqlite::Error> {
    let parsed: Value = raw_result
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_else(|| json!({}));

    if capability == "screen.capture" {
        if let Some(att_id) = parsed.get("attachment_id").and_then(|v| v.as_str()) {
            let att_info: Option<(String, i64)> = tx
                .query_row(
                    "SELECT name, size FROM attachments WHERE id = ?1 AND task_id=?2",
                    params![att_id, task_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((name, size)) = att_info else {
                return Ok(());
            };
            let payload = json!({
                "id": att_id,
                "name": name,
                "size": size
            })
            .to_string();
            tx.execute(
                "INSERT INTO chat_messages(device_id, sender, type, text, task_id, payload_json, created_at)
                 VALUES (?1, 'agent', 'media', '', ?2, ?3, ?4)",
                params![device_id, task_id, payload, now],
            )?;
        }
        return Ok(());
    }

    if capability == "device.info" || capability == "device.battery" {
        // Current Core reports `{device:{...}, core:{...}}`; keep accepting the
        // legacy flat payload so mixed Go/Rust nodes still produce full cards.
        let device = parsed.get("device").unwrap_or(&parsed);
        let core = parsed.get("core");
        let dev_meta: Option<(String, String, String, Option<i64>, Option<i64>)> = tx
            .query_row(
                "SELECT os_version, arch, desktop_state, battery_pct, charging FROM devices WHERE id = ?1",
                params![device_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        let (os_ver, arch, desk, bat, chg) = dev_meta
            .unwrap_or_else(|| (String::new(), String::new(), "headless".into(), None, None));
        let title = if capability == "device.battery" {
            "电池与供电状态"
        } else {
            "设备运行状态"
        };
        let mut card = json!({
            "title": title,
            "os_version": device.get("os_version").and_then(|v| v.as_str()).unwrap_or(&os_ver),
            "arch": device.get("arch").and_then(|v| v.as_str()).unwrap_or(&arch),
            "desktop_state": device.get("desktop_state").and_then(|v| v.as_str()).unwrap_or(&desk),
            "battery_pct": device
                .get("battery")
                .and_then(|v| v.get("percent"))
                .and_then(|v| v.as_i64())
                .or_else(|| device.get("battery_pct").and_then(|v| v.as_i64()))
                .or(bat),
            "charging": device
                .get("battery")
                .and_then(|v| v.get("charging"))
                .and_then(|v| v.as_bool())
                .or_else(|| device.get("charging").and_then(|v| v.as_bool()))
                .or_else(|| chg.map(|c| c != 0)),
        });
        if let Some(mem) = core
            .and_then(|v| v.get("memory"))
            .or_else(|| parsed.get("memory"))
        {
            card["memory"] = mem.clone();
        }
        if let Some(android) = device
            .get("android")
            .or_else(|| parsed.get("android"))
        {
            card["android"] = android.clone();
        }
        if let Some(disks) = device.get("disks") {
            card["disks"] = disks.clone();
        }
        if let Some(network) = device.get("network") {
            card["network"] = network.clone();
        }
        if let Some(displays) = device.get("displays") {
            card["displays"] = displays.clone();
        }
        if let Some(privilege) = device.get("account_privilege") {
            card["account_privilege"] = privilege.clone();
        }
        if let Some(permissions) = device.get("helper_permissions") {
            card["helper_permissions"] = permissions.clone();
        }
        if let Some(core) = core {
            card["core"] = core.clone();
        }
        if let Some(sampled_at) = parsed.get("sampled_at") {
            card["sampled_at"] = sampled_at.clone();
        }
        if let Some(errors) = parsed.get("errors") {
            card["errors"] = errors.clone();
        }
        tx.execute(
            "INSERT INTO chat_messages(device_id, sender, type, text, task_id, payload_json, created_at)
             VALUES (?1, 'agent', 'status_card', '', ?2, ?3, ?4)",
            params![device_id, task_id, card.to_string(), now],
        )?;
    }
    Ok(())
}
