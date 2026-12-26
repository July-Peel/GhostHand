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
                           AND expires_at>?1 AND assign_seq IS NOT NULL AND state IN ('queued', 'dispatched')",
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
                if !(1..=1000).contains(&prog.step_total)
                    || !(1..=prog.step_total).contains(&prog.step_index)
                    || !(1..=100).contains(&prog.attempt)
                    || prog.status != "running"
                    || prog.elapsed_ms < 0
                    || !(0..=600_000).contains(&prog.timeout_ms)
                    || prog.step_key.is_empty()
                    || prog.step_key.starts_with("tool:")
                    || prog.step_key.len() > 40
                    || prog.step_name.len() > 120
                    || prog.detail.len() > 512
                {
                    return Ok(false);
                }
                let previous = tx
                    .query_row(
                        "SELECT t.step_index,COALESCE(e.attempt,0),COALESCE(e.seq,0)
                     FROM tasks t LEFT JOIN task_events e ON e.task_id=t.id AND e.seq=(
                         SELECT MAX(seq) FROM task_events WHERE task_id=t.id AND attempt>0)
                     WHERE t.id=?1 AND t.device_id=?2 AND t.assign_seq IS NOT NULL
                       AND t.state='running' AND t.expires_at>?3",
                        params![prog.task_id, dev, now],
                        |r| {
                            Ok((
                                r.get::<_, i32>(0)?,
                                r.get::<_, i32>(1)?,
                                r.get::<_, i64>(2)?,
                            ))
                        },
                    )
                    .optional()?;
                let Some((step, attempt, seq)) = previous else {
                    return Ok(false);
                };
                if prog.step_index < step
                    || prog.step_index > step.saturating_add(1)
                    || (prog.step_index == step && prog.attempt < attempt)
                {
                    return Ok(false);
                }
                tx.execute(
                    "UPDATE tasks SET step_index=?1,step_total=?2,step_name=?3,elapsed_ms=MAX(elapsed_ms,?4),
                     last_heartbeat_at=?5,stalled=0,step_timeout_ms=MAX(30000,?6) WHERE id=?7",
                    params![prog.step_index,prog.step_total,prog.step_name,prog.elapsed_ms,now,prog.timeout_ms,prog.task_id],
                )?;
                if step == prog.step_index && attempt == prog.attempt && seq != 0 {
                    tx.execute("UPDATE task_events SET step_key=?1,step_name=?2,detail=?3,
                        elapsed_ms=MAX(elapsed_ms,?4) WHERE task_id=?5 AND seq=?6 AND status='running'",
                        params![prog.step_key,prog.step_name,prog.detail,prog.elapsed_ms,prog.task_id,seq])?;
                } else {
                    finish_active_step(
                        tx,
                        &prog.task_id,
                        if step == prog.step_index {
                            "failed"
                        } else {
                            "succeeded"
                        },
                        now,
                    )?;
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
                if hb.heartbeat_only != (frame.seq == 0)
                    || (!hb.heartbeat_only
                        && !matches!(
                            hb.state,
                            TaskState::Running | TaskState::Paused | TaskState::Cancelling
                        ))
                {
                    return Ok(false);
                }
                let active = tx
                    .query_row(
                        "SELECT state,control,stalled FROM tasks WHERE id=?1 AND device_id=?2
                     AND assign_seq IS NOT NULL AND expires_at>?3
                     AND state IN ('running','paused','waiting_user','cancelling')",
                        params![hb.task_id, dev, now],
                        |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, bool>(2)?,
                            ))
                        },
                    )
                    .optional()?;
                let Some((previous, control, stalled)) = active else {
                    return Ok(false);
                };
                tx.execute(
                    "UPDATE tasks SET last_heartbeat_at=?1,stalled=0 WHERE id=?2",
                    params![now, hb.task_id],
                )?;
                // A regular task heartbeat (including one from an older Core) is
                // not evidence that a specific command is still making progress.
                if hb.heartbeat_only && previous == "running" && hb.state == TaskState::Running
                    && gh_protocol::is_valid_ulid(&hb.call_id)
                {
                    let (phase, detail) = if hb.returning {
                        ("returning", "等待结果回传")
                    } else {
                        ("running", "节点执行中")
                    };
                    let changed = tx.execute(
                        "UPDATE task_events SET status=?1,detail=?2,elapsed_ms=MAX(elapsed_ms,?3-created_at)
                         WHERE task_id=?4 AND step_key='tool:'||?5 AND status IN ('queued','running')
                           AND EXISTS(SELECT 1 FROM brain_calls WHERE task_id=?4 AND id=?5 AND result_json IS NULL)",
                        params![phase, detail, now, hb.task_id, hb.call_id],
                    )?;
                    if changed > 0 {
                        crate::workbench::events::record_change_in_tx(tx, dev)?;
                        return Ok(false);
                    }
                }
                // Zero-sequence heartbeat frames cannot move steps, acknowledge
                // controls or resume a suspended approval.
                if hb.heartbeat_only || previous == "cancelling" {
                    if !stalled {
                        return Ok(false);
                    }
                } else if hb.state == TaskState::Cancelling {
                    tx.execute("UPDATE tasks SET state='cancelling',control='cancel',cancel_at=?1 WHERE id=?2",
                        params![now,hb.task_id])?;
                    tx.execute(
                        "UPDATE confirmations SET decision='cancelled',decided_at=?1
                        WHERE task_id=?2 AND decision='pending'",
                        params![now, hb.task_id],
                    )?;
                    append_task_event_in_tx(
                        tx,
                        &hb.task_id,
                        "control",
                        "设备控制",
                        "cancelling",
                        "设备端请求终止任务",
                        0,
                        0,
                        now,
                    )?;
                } else {
                    let paused = hb.state == TaskState::Paused;
                    let action = if paused { "pause" } else { "resume" };
                    if (control.is_empty() || control == action)
                        && (paused || previous != "waiting_user" || control == "resume")
                    {
                        let waiting:bool = tx.query_row(
                            "SELECT EXISTS(SELECT 1 FROM confirmations WHERE task_id=?1 AND decision='pending')",
                            [&hb.task_id], |r|r.get(0))?;
                        let next = if paused {
                            "paused"
                        } else if waiting {
                            "waiting_user"
                        } else {
                            "running"
                        };
                        if next != previous || control == action {
                            tx.execute(
                                "UPDATE tasks SET state=?1,control='' WHERE id=?2",
                                params![next, hb.task_id],
                            )?;
                            append_task_event_in_tx(
                                tx,
                                &hb.task_id,
                                "control",
                                "设备控制",
                                next,
                                if paused {
                                    "任务已暂停"
                                } else if waiting {
                                    "等待管理员确认"
                                } else {
                                    "任务已继续"
                                },
                                0,
                                0,
                                now,
                            )?;
                        }
                    }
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
                        | TaskState::Unknown
                ) {
                    return Ok(false);
                }
                let active = tx.query_row(
                    "SELECT capability,state,step_index FROM tasks WHERE id=?1 AND device_id=?2
                     AND assign_seq IS NOT NULL AND expires_at>?3
                     AND state IN ('queued','dispatched','running','paused','waiting_user','cancelling')",
                    params![res.task_id,dev,now], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,i32>(2)?))
                ).optional()?;
                let Some((capability, previous, step)) = active else {
                    return Ok(false);
                };
                if res.state == TaskState::Expired && step != 0 && previous != "cancelling" {
                    return Ok(false);
                }
                let mut final_state = task_state_to_str(res.state);
                let mut err_code = res
                    .error_code
                    .as_ref()
                    .and_then(|code| serde_json::to_value(code).ok())
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default();
                if res.state == TaskState::Unknown {
                    err_code = "E_EXTERNAL_UNKNOWN".into();
                }
                let mut card = res.result.as_deref().map(|r| r.get().to_owned());
                if previous == "cancelling" {
                    final_state = "cancelled";
                    err_code = "E_CANCELLED".into();
                    card = None;
                } else if capability == "screen.capture" && res.state == TaskState::Succeeded {
                    let nested = card
                        .as_deref()
                        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                        .and_then(|data| data["attachment_id"].as_str().map(str::to_owned));
                    let id = if res.attachment_id.is_empty() {
                        nested.as_deref().unwrap_or("")
                    } else {
                        &res.attachment_id
                    };
                    let confirmed = !id.is_empty()
                        && nested.as_deref().map_or(true, |v| v == id)
                        && tx.query_row(
                            "SELECT EXISTS(SELECT 1 FROM attachments
                            WHERE id=?1 AND task_id=?2 AND size>0 AND mime LIKE 'image/%')",
                            params![id, res.task_id],
                            |r| r.get::<_, bool>(0),
                        )?;
                    if confirmed {
                        card = Some(json!({"attachment_id":id}).to_string());
                    } else {
                        final_state = "failed";
                        err_code = "E_UPLOAD".into();
                    }
                }
                let n = tx.execute(
                        "UPDATE tasks
                         SET state = ?1,
                             error_code = ?2,
                             finished_at = COALESCE(finished_at, ?3),
                             last_heartbeat_at = ?3,
                             stalled = 0,
                             control = ''
                         WHERE id = ?4 AND device_id = ?5 AND expires_at>?3 AND assign_seq IS NOT NULL
                           AND (state IN ('queued','dispatched','running','paused','waiting_user')
                               OR (state='cancelling' AND ?1='cancelled'))
                           AND (source='quick' OR (?1 IN ('failed','expired','cancelled','unknown') AND source='brain'))",
                        params![final_state, err_code, now, res.task_id, dev],
                    )?;
                if n > 0 {
                    tx.execute("UPDATE confirmations SET decision='cancelled',decided_at=?1 WHERE task_id=?2 AND decision='pending'",params![now,res.task_id])?;
                    finish_active_step(tx, &res.task_id, final_state, now)?;
                    tx.execute("DELETE FROM screenshot_tickets WHERE task_id=?1 AND token_hash NOT LIKE 'used:%'",[&res.task_id])?;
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
                    if final_state == "succeeded" {
                        publish_quick_task_result_card(
                            tx,
                            dev,
                            &res.task_id,
                            &capability,
                            card.as_deref(),
                            now,
                        )?;
                    }
                }
            }
        }
        MessageType::UploadRequest => {
            if let Ok(req) = serde_json::from_str::<ScreenshotRequestPayload>(raw_payload) {
                if !gh_protocol::is_valid_ulid(&req.request_id)
                    || (!req.upload_id.is_empty() && !gh_protocol::is_valid_ulid(&req.upload_id))
                    || (!req.mime.is_empty() && req.mime != "image/jpeg")
                    || req.size > gh_protocol::MAX_SCREENSHOT_SIZE as u64
                    || (!req.sha256.is_empty()
                        && (req.sha256.len() != 64
                            || !req.sha256.bytes().all(|b| b.is_ascii_hexdigit())))
                {
                    return Ok(false);
                }
                let deadline: Option<i64> = tx.query_row(
                    "SELECT expires_at FROM tasks t
                     WHERE t.id=?1 AND t.device_id=?2 AND t.assign_seq IS NOT NULL
                       AND t.expires_at>?3 AND t.state IN ('running','paused')
                       AND ((t.source='quick' AND t.capability='screen.capture')
                         OR (t.source IN ('brain','mcp') AND EXISTS(
                            SELECT 1 FROM brain_calls b WHERE b.task_id=t.id AND b.id=?4 AND b.tool IN (?5,?6) AND b.result_json IS NULL)))",
                    params![req.task_id,dev,now,req.upload_id,gh_protocol::TOOL_OBSERVE,gh_protocol::TOOL_BROWSER_ACT], |r| r.get(0),
                ).optional()?;
                if let Some(deadline) = deadline {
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
                        let tok_digest =
                            token_hash(&raw_tok).map_err(|_| rusqlite::Error::InvalidQuery)?;
                        let exp = deadline.min(now.saturating_add(5 * 60 * 1000));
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
                if !res.attachment_id.is_empty() && !tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM attachments WHERE id=?1 AND task_id=?2 AND upload_id=?3)",
                    params![res.attachment_id,res.task_id,res.call_id], |r| r.get::<_,bool>(0))? {
                    return Ok(false);
                }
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
                let (status, detail) = tool_result_status(&res);
                settle_tool_event(tx, &res.task_id, &res.call_id, status, &detail, now)?;
                // Only the first successful result can publish its media. A
                // duplicate, cancelled or stale call never reaches this point.
                if res.error.is_empty() && !res.attachment_id.is_empty() {
                    tx.execute(
                        "INSERT INTO chat_messages(device_id,sender,type,text,task_id,payload_json,created_at)
                         SELECT t.device_id,'agent','media','',t.id,
                                json_object('id',a.id,'name',a.name,'size',a.size),?1
                         FROM tasks t JOIN attachments a ON a.task_id=t.id
                         JOIN brain_calls b ON b.task_id=t.id AND b.id=a.upload_id
                         WHERE t.device_id=?2 AND t.id=?3 AND a.id=?4 AND b.id=?5
                            AND t.source IN ('brain','chat') AND b.tool IN (?6,?7)
                            AND a.size>0 AND a.mime='image/jpeg'",
                        params![now,dev,res.task_id,res.attachment_id,res.call_id,
                            gh_protocol::TOOL_OBSERVE,gh_protocol::TOOL_BROWSER_ACT],
                    )?;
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

pub(crate) fn tool_result_status(res: &MCPResult) -> (&'static str, String) {
    let data = res.data.as_deref().and_then(|v| serde_json::from_str::<Value>(v.get()).ok());
    if matches!(res.error.as_str(), "E_TIMEOUT" | "E_EXTERNAL_UNKNOWN")
        || data.as_ref().is_some_and(|v| v["timed_out"] == true)
    {
        return ("unknown", if res.error == "E_EXTERNAL_UNKNOWN" {
            "执行结果待核实".into()
        } else {
            "节点执行超时，可能已部分执行".into()
        });
    }
    if !res.error.is_empty() {
        // Never put raw output, command text or credentials in the event stream.
        let code = res.error.split([':', ' ']).next().unwrap_or_default();
        let label = if code.starts_with("E_") && code.len() <= 64
            && code.bytes().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
        {
            code
        } else {
            "节点返回执行错误"
        };
        return ("failed", label.to_owned());
    }
    if let Some(code) = data.as_ref().and_then(|v| v["exit_code"].as_i64()).filter(|c| *c != 0) {
        return ("failed", format!("命令退出码 {code}"));
    }
    if data.as_ref().map_or(true, Value::is_null) && res.attachment_id.is_empty() {
        return ("unknown", "未返回数据，执行结果待核实".into());
    }
    if data.as_ref().is_some_and(|v| v["truncated"] == true) {
        return ("succeeded", "已收到结果，输出已截断".into());
    }
    ("succeeded", "已收到结果".into())
}

pub(crate) fn settle_tool_event(
    tx: &rusqlite::Transaction<'_>,
    task: &str,
    call: &str,
    status: &str,
    detail: &str,
    now: i64,
) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE task_events SET status=?1,detail=?2,elapsed_ms=MAX(elapsed_ms,?3-created_at)
         WHERE task_id=?4 AND step_key='tool:'||?5 AND status IN ('queued','running','returning')",
        params![status,detail,now,task,call],
    )?;
    Ok(())
}

pub(crate) fn finish_active_step(
    tx: &rusqlite::Transaction<'_>,
    task_id: &str,
    status: &str,
    now: i64,
) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE task_events SET status=CASE WHEN ?1='cancelled' THEN 'cancelled' ELSE 'unknown' END,
            detail='任务已结束，未收到工具回执',elapsed_ms=MAX(elapsed_ms,?2-created_at)
         WHERE task_id=?3 AND step_key LIKE 'tool:%' AND status IN ('queued','running','returning')
           AND EXISTS(SELECT 1 FROM tasks WHERE id=?3 AND finished_at IS NOT NULL)",
        params![status, now, task_id],
    )?;
    tx.execute(
        "UPDATE task_events SET status=?1,elapsed_ms=MAX(elapsed_ms,?2-created_at)
        WHERE task_id=?3 AND status='running' AND seq=(
            SELECT MAX(seq) FROM task_events WHERE task_id=?3 AND attempt>0)",
        params![status, now, task_id],
    )?;
    Ok(())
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
        if let Some(android) = device.get("android").or_else(|| parsed.get("android")) {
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
