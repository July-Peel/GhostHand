//! Task controls, confirmation decisions, and device auto-approve policy.

use gh_protocol::{now_unix_ms, MessageType, TaskControl};
use rusqlite::{params, OptionalExtension};

use crate::agents::outbox::enqueue_outbox_in_tx;
use crate::db::{DbError, SqliteStore};
use crate::workbench::reports::append_task_event_in_tx;

pub async fn set_device_auto_approve(
    main: &SqliteStore,
    device_id: &str,
    user_id: i64,
    auto_approve: bool,
) -> Result<bool, DbError> {
    let dev = device_id.to_owned();
    let changed = main
        .write(move |tx| {
            let now = now_unix_ms();
            let platform: Option<String> = tx
                .query_row(
                    "SELECT d.platform FROM devices d JOIN device_credentials c ON c.device_id=d.id
                     WHERE d.id=?1 AND d.is_demo=0 AND c.revoked_at IS NULL",
                    params![dev],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(platform) = platform else {
                return Ok(false);
            };
            if auto_approve && platform == "android" {
                return Ok(false);
            }
            let n = tx.execute(
                "UPDATE devices SET auto_approve = ?1 WHERE id = ?2",
                params![auto_approve as i64, dev],
            )?;
            if n > 0 {
                let detail = serde_json::json!({ "auto_approve": auto_approve }).to_string();
                tx.execute(
                    "INSERT INTO audit_logs(user_id, device_id, action, detail_json, created_at)
                     VALUES (?1, ?2, 'device.policy.auto_approve', ?3, ?4)",
                    params![user_id, dev, detail, now],
                )?;
                crate::workbench::events::record_change_in_tx(tx, &dev)?;

                // 对齐 Go `approveTargetConfirmations`：非 Android 设备开启自动批准时，自动放行指向该设备的待审确认。
                if auto_approve && platform != "android" {
                    let mut stmt = tx.prepare(
                        "SELECT c.id, c.task_id, t.device_id
                         FROM confirmations c
                         JOIN tasks t ON t.id = c.task_id
                         WHERE c.decision = 'pending' AND t.source<>'mcp_approval'
                           AND NOT EXISTS(SELECT 1 FROM chat_messages m WHERE m.task_id=t.id AND m.type='confirm_card'
                               AND json_valid(m.payload_json) AND json_extract(m.payload_json,'$.id')=c.id
                               AND json_extract(m.payload_json,'$.manual_only')=1)
                           AND t.state = 'waiting_user' AND t.expires_at>?2 AND c.created_at>?2-300000
                           AND (t.device_id='__chat__' OR EXISTS(
                               SELECT 1 FROM device_credentials o WHERE o.device_id=t.device_id AND o.revoked_at IS NULL))
                           AND COALESCE(NULLIF(c.target_device_id, ''), t.device_id) = ?1",
                    )?;
                    let pending_rows = stmt
                        .query_map(params![dev, now], |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, String>(2)?,
                            ))
                        })?
                        .collect::<Result<Vec<_>, _>>()?;
                    drop(stmt);
                    for (cid, tid, owner_dev) in pending_rows {
                        let updated = tx.execute(
                            "UPDATE confirmations SET decision = 'approved', decided_at = ?1
                             WHERE id = ?2 AND decision = 'pending'",
                            params![now, cid],
                        )?;
                        if updated > 0 {
                            tx.execute(
                                "UPDATE tasks SET state = 'running' WHERE id = ?1 AND state = 'waiting_user'",
                                params![tid],
                            )?;
                            audit_confirmation(tx, user_id, &owner_dev, &dev, &tid, &cid, "approved", "device_policy", now)?;
                            if owner_dev != dev {
                                crate::workbench::events::record_change_in_tx(tx, &owner_dev)?;
                            }
                        }
                    }
                }
            }
            Ok(n > 0)
        })
        .await?;
    Ok(changed)
}

/// Preserve reliable sequence numbers when cancelling unacknowledged work.
pub(crate) fn withdraw(
    tx: &rusqlite::Transaction<'_>,
    device: &str,
    ctrl: &TaskControl,
) -> rusqlite::Result<()> {
    // An online writer may already have read the frames being replaced. Send a
    // fresh cancellation at a new sequence as well in that case.
    let already_queued: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM outbox WHERE device_id=?1
          AND json_extract(envelope_json,'$.type')='task.cancel'
          AND json_extract(envelope_json,'$.payload.task_id')=?2
          AND (?3=0 OR json_extract(envelope_json,'$.payload.force')=1))",
        params![device, ctrl.task_id, ctrl.force],
        |r| r.get(0),
    )?;
    replace_pending_commands(tx, device, ctrl)?;
    if !already_queued {
        enqueue_outbox_in_tx(tx, device, MessageType::TaskCancel, ctrl)?;
    }
    Ok(())
}

pub(crate) fn replace_pending_commands(
    tx: &rusqlite::Transaction<'_>,
    device: &str,
    ctrl: &TaskControl,
) -> rusqlite::Result<usize> {
    let payload = serde_json::to_string(ctrl)
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    tx.execute("UPDATE outbox SET envelope_json=json_set(envelope_json,'$.type','task.cancel','$.payload',json(?1))
        WHERE device_id=?2 AND json_extract(envelope_json,'$.payload.task_id')=?3
          AND json_extract(envelope_json,'$.type') IN ('task.assign','mcp.tool_call','task.resume','task.pause')",
        params![payload,device,ctrl.task_id])
}

pub async fn control_task(
    main: &SqliteStore,
    user: i64,
    device_id: &str,
    task_id: &str,
    action: &str,
) -> Result<bool, DbError> {
    let (dev, tid, act) = (device_id.to_owned(), task_id.to_owned(), action.to_owned());
    main.write(move|tx|{
        let now=now_unix_ms();
        let row=tx.query_row("SELECT state,assign_seq IS NOT NULL,source FROM tasks WHERE id=?1 AND device_id=?2",
            params![tid,dev],|r|Ok((r.get::<_,String>(0)?,r.get::<_,bool>(1)?,r.get::<_,String>(2)?))).optional()?;
        let Some((prev,assigned,source))=row else{return Ok(false)};
        if act=="force" && !tx.query_row("SELECT lane='ui' AND control<>'force' AND (stalled=1 OR
            (state='cancelling' AND cancel_at IS NOT NULL AND cancel_at<=?1-5000)) FROM tasks WHERE id=?2",
            params![now,tid],|r|r.get::<_,bool>(0))?{return Ok(false)}
        let (next,wire)=match (act.as_str(),prev.as_str()){
            ("pause","running")=>("paused",MessageType::TaskPause),
            ("resume","paused")=>{
                let pending:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM confirmations WHERE task_id=?1 AND decision='pending')",
                    [&tid],|r|r.get(0))?;
                (if pending {"waiting_user"} else {"running"},MessageType::TaskResume)
            },
            ("cancel","cancelled"|"cancelling")=>return Ok(true),
            ("cancel"|"force","queued"|"dispatched"|"running"|"waiting_user"|"paused"|"cancelling")=>{
                let immediate=!assigned || act=="force" || prev=="queued" || source=="brain";
                (if immediate{"cancelled"}else{"cancelling"},MessageType::TaskCancel)
            }
            _=>return Ok(false),
        };
        let cancel=wire==MessageType::TaskCancel;
        if cancel{
            tx.execute("UPDATE confirmations SET decision='cancelled',decided_at=?1 WHERE task_id=?2 AND decision='pending'",params![now,tid])?;
        }
        let ctrl=TaskControl{task_id:tid.clone(),force:act=="force"};
        if assigned{
            if cancel{withdraw(tx,&dev,&ctrl)?;}else{enqueue_outbox_in_tx(tx,&dev,wire,&ctrl)?;}
        }
        tx.execute("UPDATE tasks SET state=?1,control=CASE WHEN assign_seq IS NULL THEN '' ELSE ?2 END,cancel_at=CASE WHEN ?3 THEN ?4 ELSE cancel_at END,
            finished_at=CASE WHEN ?1='cancelled' THEN ?4 ELSE finished_at END,
            error_code=CASE WHEN ?1='cancelled' THEN 'E_CANCELLED' ELSE error_code END WHERE id=?5",
            params![next,act,cancel,now,tid])?;
        if next=="cancelled" { super::reports::finish_active_step(tx,&tid,next,now)?; }
        append_task_event_in_tx(tx,&tid,"control","人工控制",next,&format!("管理员执行操作：{act}"),0,0,now)?;
        tx.execute("INSERT INTO audit_logs(user_id,device_id,action,detail_json,created_at)
            VALUES(?1,?2,?3,json_object('task_id',?4),?5)",params![user,dev,format!("task.{act}"),tid,now])?;
        crate::workbench::events::record_change_in_tx(tx, &dev)?;
        Ok(true)
    }).await
}

#[allow(clippy::too_many_arguments)]
fn audit_confirmation(
    tx: &rusqlite::Transaction<'_>,
    user: i64,
    owner: &str,
    target: &str,
    task: &str,
    confirmation: &str,
    decision: &str,
    source: &str,
    now: i64,
) -> rusqlite::Result<()> {
    // No action parameters, screenshots or free-text summaries in the audit log.
    let action: Option<String> = tx
        .query_row(
            "SELECT json_extract(payload_json,'$.risk_action') FROM chat_messages
         WHERE device_id=?1 AND task_id=?2 AND type='confirm_card' AND json_valid(payload_json)
           AND json_extract(payload_json,'$.id')=?3 ORDER BY id DESC LIMIT 1",
            params![owner, task, confirmation],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten();
    let risk = crate::brain::chat_plan::controller_risk(action.as_deref().unwrap_or_default());
    tx.execute(
        "INSERT INTO audit_logs(user_id,device_id,action,detail_json,created_at)
         VALUES(?1,?2,'task.confirm',json_object('task_id',?3,'confirmation_id',?4,
         'decision',?5,'source',?6,'owner_device_id',?7,'target_device_id',?8,'risk_level',?10),?9)",
        params![user, owner, task, confirmation, decision, source, owner, target, now, risk],
    )?;
    Ok(())
}

/// Retire the old credential's active tasks, including model-only tasks that
/// never received an assignment sequence. Restoring access cannot revive them.
pub(crate) fn retire_device_tasks(
    tx: &rusqlite::Transaction<'_>,
    device: &str,
    now: i64,
) -> rusqlite::Result<()> {
    cancel_device_confirmations(tx, device, now)?;
    let mut stmt=tx.prepare(
        "UPDATE tasks SET state=CASE WHEN assign_seq IS NULL THEN 'cancelled' ELSE 'unknown' END,
         error_code=CASE WHEN assign_seq IS NULL THEN 'E_CANCELLED' ELSE 'E_EXTERNAL_UNKNOWN' END,
         step_name='设备凭证已变更',stalled=0,control='',finished_at=?2
         WHERE device_id=?1 AND state IN ('queued','dispatched','running','paused','waiting_user','cancelling')
         RETURNING id,state")?;
    let rows = stmt
        .query_map(params![device, now], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(stmt);
    for (tid, status) in rows {
        super::reports::finish_active_step(tx, &tid, &status, now)?;
        append_task_event_in_tx(
            tx,
            &tid,
            "finish",
            "设备凭证已变更",
            &status,
            "原会话已终止，请核对设备执行结果。",
            0,
            0,
            now,
        )?;
    }
    tx.execute(
        "DELETE FROM screenshot_tickets WHERE task_id IN (SELECT id FROM tasks WHERE device_id=?1)",
        [device],
    )?;
    // Credentials changed. Neither stale commands nor their sequence numbers
    // are valid for the new authenticated device session.
    tx.execute("DELETE FROM outbox WHERE device_id=?1", [device])?;
    tx.execute("DELETE FROM device_inbox WHERE device_id=?1", [device])?;
    tx.execute(
        "UPDATE devices SET agent_ack=0,controller_seq=0,controller_ack=0 WHERE id=?1",
        [device],
    )?;
    Ok(())
}

/// Invalidate outstanding decisions when the target's identity changes, including
/// approvals displayed in another device's chat.
pub(crate) fn cancel_device_confirmations(
    tx: &rusqlite::Transaction<'_>,
    device: &str,
    now: i64,
) -> rusqlite::Result<()> {
    let mut stmt = tx.prepare(
        "SELECT DISTINCT t.device_id FROM confirmations c JOIN tasks t ON t.id=c.task_id
         WHERE c.decision='pending' AND (c.target_device_id=?1 OR t.device_id=?1)",
    )?;
    let owners = stmt
        .query_map([device], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(stmt);
    tx.execute(
        "UPDATE confirmations SET decision='cancelled', decided_at=?2
                WHERE decision='pending' AND (target_device_id=?1 OR task_id IN (
                    SELECT id FROM tasks WHERE device_id=?1))",
        params![device, now],
    )?;
    for owner in owners {
        if owner != device {
            crate::workbench::events::record_change_in_tx(tx, &owner)?;
        }
    }
    Ok(())
}

/// 写入管理员对高风险操作的确认/拒绝决策，并同步推进父任务状态以便等待中的大脑恢复执行。
pub async fn decide_confirmation(
    main: &SqliteStore,
    device_id: &str,
    confirmation_id: &str,
    user_id: i64,
    approve: bool,
) -> Result<bool, DbError> {
    let dev = device_id.to_owned();
    let cid = confirmation_id.to_owned();
    let decision = if approve { "approved" } else { "denied" };
    main.write(move |tx| {
        let now = now_unix_ms();
        let task_row: Option<(String, String, bool, String)> = tx
            .query_row(
                "SELECT c.task_id, t.device_id, t.assign_seq IS NOT NULL,
                        COALESCE(NULLIF(c.target_device_id,''), t.device_id)
                 FROM confirmations c
                 JOIN tasks t ON t.id = c.task_id
                 WHERE c.id = ?1 AND c.decision = 'pending'
                   AND c.created_at > ?3 - 300000
                   AND t.state IN ('waiting_user', 'paused') AND t.expires_at > ?3
                   AND (c.target_device_id = ?2 OR t.device_id = ?2)
                   AND (NOT ?4 OR (
                      (t.device_id='__chat__' OR EXISTS(SELECT 1 FROM device_credentials o
                          WHERE o.device_id=t.device_id AND o.revoked_at IS NULL))
                      AND (COALESCE(NULLIF(c.target_device_id,''),t.device_id)='__chat__'
                           OR EXISTS(SELECT 1 FROM device_credentials d
                             WHERE d.device_id=COALESCE(NULLIF(c.target_device_id,''),t.device_id)
                               AND d.revoked_at IS NULL))
                   ))",
                params![cid, dev, now, approve],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((task_id, owner_dev, assigned, target)) = task_row else {
            return Ok(false);
        };
        let n = tx.execute(
            "UPDATE confirmations SET decision = ?1, decided_at = ?2
             WHERE id = ?3 AND decision = 'pending'",
            params![decision, now, cid],
        )?;
        if n > 0 {
            let next_task_state = if approve { "running" } else { "cancelled" };
            tx.execute(
                "UPDATE tasks
                 SET state = CASE WHEN state='paused' AND ?1='running' THEN 'paused' ELSE ?1 END,
                     finished_at = CASE WHEN ?1 = 'cancelled' THEN ?2 ELSE finished_at END,
                     error_code = CASE WHEN ?1 = 'cancelled' THEN 'E_CANCELLED' ELSE error_code END
                 WHERE id = ?3 AND state IN ('waiting_user', 'paused')",
                params![next_task_state, now, task_id],
            )?;
            if !approve {
                super::reports::finish_active_step(tx, &task_id, "cancelled", now)?;
                if assigned {
                    withdraw(
                        tx,
                        &owner_dev,
                        &TaskControl {
                            task_id: task_id.clone(),
                            force: false,
                        },
                    )?;
                }
                tx.execute(
                    "INSERT INTO chat_messages(device_id, sender, type, text, task_id, created_at)
                     SELECT ?1, 'agent', 'text', '管理员已拒绝高风险操作，任务已取消。', ?2, ?3 WHERE NOT EXISTS(SELECT 1 FROM tasks WHERE id=?2 AND source='mcp_approval')",
                    params![owner_dev, task_id, now],
                )?;
            }
            append_task_event_in_tx(
                tx,
                &task_id,
                "confirm",
                "人工确认",
                decision,
                if approve {
                    "管理员已批准高风险操作"
                } else {
                    "管理员已拒绝高风险操作"
                },
                0,
                0,
                now,
            )?;
            audit_confirmation(
                tx, user_id, &owner_dev, &target, &task_id, &cid, decision, "manual", now,
            )?;
            crate::workbench::events::record_change_in_tx(tx, &owner_dev)?;
            if owner_dev != target
                && tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM devices WHERE id=?1)",
                    [&target],
                    |r| r.get::<_, bool>(0),
                )?
            {
                crate::workbench::events::record_change_in_tx(tx, &target)?;
            }
        }
        Ok(n > 0)
    })
    .await
}

/// Tasks owned by a lost controller session cannot safely replay earlier tool calls.
pub(crate) fn sweep_in_tx(
    tx: &rusqlite::Transaction<'_>,
    startup: bool,
    now: i64,
) -> rusqlite::Result<std::collections::BTreeSet<String>> {
    let mut devices = std::collections::BTreeSet::new();
    // A disconnected or corrupted trial must not keep the upgrade slot
    // occupied forever. A verified late receipt can still resolve this status.
    // Allow up to 20 minutes for slow binary downloads plus 5 minutes for trial confirmation.
    let mut expired_trials = tx.prepare(
        "UPDATE device_operations SET state='unknown', detail=?1, finished_at=?2
         WHERE state='queued' AND kind IN ('agent.update','agent.rollback')
           AND (detail LIKE 'stage=staged:%' OR detail LIKE 'stage=rollback_requested:%'
                OR detail=?3)
           AND created_at<=?2-1500000 RETURNING device_id,id,kind",
    )?;
    let trials = expired_trials
        .query_map(params![crate::agents::hub::TRIAL_TIMEOUT, now, crate::agents::pair::LINUX_UPDATE_RECONNECT], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(expired_trials);
    for (dev, id, kind) in trials {
        tx.execute(
            "INSERT INTO audit_logs(device_id,action,detail_json,created_at)
            VALUES(?1,'device.update.result',json_object('operation_id',?2,'kind',?3,
            'state','unknown','stage','timeout'),?4)",
            params![dev, id, kind, now],
        )?;
        devices.insert(dev);
    }
    let mut stalled=tx.prepare("UPDATE tasks SET stalled=1 WHERE stalled=0 AND state IN ('running','cancelling')
        AND source<>'chat' AND assign_seq IS NOT NULL AND last_heartbeat_at+MAX(30000,step_timeout_ms)<=?1
        AND device_id IN (SELECT id FROM devices WHERE is_demo=0) RETURNING device_id")?;
    for dev in stalled.query_map([now], |r| r.get::<_, String>(0))? {
        devices.insert(dev?);
    }
    drop(stalled);
    for dev in &devices {
        crate::workbench::events::record_change_in_tx(tx, dev)?;
    }
    let mut stmt=tx.prepare("SELECT id,device_id,assign_seq IS NOT NULL,state,expires_at
         FROM tasks WHERE state IN ('queued','dispatched','running','paused','waiting_user','cancelling')
         AND (expires_at<=?1 OR (?2 AND source IN ('brain','chat','mcp','mcp_approval')) OR (state='cancelling' AND cancel_at<=?1-30000))")?;
    let rows = stmt
        .query_map(params![now, startup], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, bool>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);
    for (id, dev, assigned, state, expires) in rows {
        let (next, code, detail) = if state == "cancelling" {
            (
                "cancelled",
                "E_CANCELLED",
                "已停止等待取消回执，节点执行结果未知",
            )
        } else if expires <= now {
            ("expired", "E_TIMEOUT", "任务已超过截止时间")
        } else {
            (
                "failed",
                "E_BRAIN_INTERRUPTED",
                "控制器重启中断了任务，请确认执行结果后再重试",
            )
        };
        if assigned {
            let ctrl = TaskControl {
                task_id: id.clone(),
                force: false,
            };
            if startup {
                // There is no live sender during startup. The next handshake
                // reconciles running inventory even for an old, full queue.
                if replace_pending_commands(tx, &dev, &ctrl)? == 0 {
                    match withdraw(tx, &dev, &ctrl) {
                        Err(rusqlite::Error::InvalidParameterName(key))
                            if key == "E_BUSY:outbox" =>
                        {
                            tracing::warn!(device_id=%dev, task_id=%id, "startup cancellation deferred to inventory reconciliation");
                        }
                        result => result?,
                    }
                }
            } else {
                withdraw(tx, &dev, &ctrl)?;
            }
        }
        tx.execute("UPDATE tasks SET state=?1,error_code=?2,step_name=?3,finished_at=?4,stalled=0,control='' WHERE id=?5",params![next,code,detail,now,id])?;
        super::reports::finish_active_step(tx, &id, next, now)?;
        append_task_event_in_tx(tx, &id, "finish", "任务结束", next, detail, 0, 0, now)?;
        crate::workbench::events::record_change_in_tx(tx, &dev)?;
        devices.insert(dev);
    }
    tx.execute("UPDATE confirmations SET decision='cancelled',decided_at=?1 WHERE decision='pending'
         AND NOT EXISTS(SELECT 1 FROM tasks WHERE id=confirmations.task_id AND state IN ('waiting_user','paused'))",[now])?;
    // Separate transient MCP receipts from user chat history. Queue storage removal before cascading rows.
    tx.execute("INSERT OR IGNORE INTO chat_attachment_deletions(id,storage_backend,storage_key,thumb_key,storage_ref)
        SELECT a.id,a.storage_backend,a.storage_key,a.thumb_key,a.storage_ref FROM attachments a
        JOIN tasks t ON a.task_id=t.id WHERE t.source='mcp' AND t.finished_at<?1",[now-300_000])?;
    tx.execute(
        "DELETE FROM tasks WHERE (source='mcp' AND finished_at<?1)
        OR (source='mcp_approval' AND expires_at<=?2)",
        params![now - 300_000, now],
    )?;
    Ok(devices)
}

pub(crate) async fn maintain_tasks(state: &crate::AppState) {
    match state
        .stores
        .main
        .write(|tx| Ok(sweep_in_tx(tx, false, now_unix_ms())?))
        .await
    {
        Ok(changed) => {
            for dev in changed {
                state.hub.wake_outbox(&dev);
                state.events.device_changed(dev);
            }
        }
        Err(e) => tracing::warn!(error=%e,"task maintenance failed"),
    }
}
