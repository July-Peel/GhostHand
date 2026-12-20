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
    let now = now_unix_ms();
    let changed = main
        .write(move |tx| {
            let platform: Option<String> = tx
                .query_row(
                    "SELECT platform FROM devices WHERE id = ?1",
                    params![dev],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(platform) = platform else {
                return Ok(false);
            };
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
                         WHERE c.decision = 'pending'
                           AND t.state = 'waiting_user'
                           AND COALESCE(NULLIF(c.target_device_id, ''), t.device_id) = ?1",
                    )?;
                    let pending_rows = stmt
                        .query_map(params![dev], |r| {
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
    let payload = serde_json::to_string(ctrl)
        .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    tx.execute("UPDATE outbox SET envelope_json=json_set(envelope_json,'$.type','task.cancel','$.payload',json(?1))
        WHERE device_id=?2 AND json_extract(envelope_json,'$.payload.task_id')=?3
          AND json_extract(envelope_json,'$.type') IN ('task.assign','mcp.tool_call','task.resume','task.pause')",
        params![payload,device,ctrl.task_id])?;
    enqueue_outbox_in_tx(tx, device, MessageType::TaskCancel, ctrl)?;
    Ok(())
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
            ("resume","paused")=>("running",MessageType::TaskResume),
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
        tx.execute("UPDATE tasks SET state=?1,control=?2,cancel_at=CASE WHEN ?3 THEN ?4 ELSE cancel_at END,
            finished_at=CASE WHEN ?1='cancelled' THEN ?4 ELSE finished_at END,
            error_code=CASE WHEN ?1='cancelled' THEN 'E_CANCELLED' ELSE error_code END WHERE id=?5",
            params![next,act,cancel,now,tid])?;
        append_task_event_in_tx(tx,&tid,"control","人工控制",next,&format!("管理员执行操作：{act}"),0,0,now)?;
        tx.execute("INSERT INTO audit_logs(user_id,device_id,action,detail_json,created_at)
            VALUES(?1,?2,?3,json_object('task_id',?4),?5)",params![user,dev,format!("task.{act}"),tid,now])?;
        crate::workbench::events::record_change_in_tx(tx, &dev)?;
        Ok(true)
    }).await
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
    let now = now_unix_ms();
    main.write(move |tx| {
        let task_row: Option<(String, String, bool)> = tx
            .query_row(
                "SELECT c.task_id, t.device_id, t.assign_seq IS NOT NULL
                 FROM confirmations c
                 JOIN tasks t ON t.id = c.task_id
                 WHERE c.id = ?1 AND c.decision = 'pending'
                   AND c.created_at > ?3 - 300000
                   AND t.state IN ('waiting_user', 'paused') AND t.expires_at > ?3
                   AND (c.target_device_id = ?2 OR t.device_id = ?2)",
                params![cid, dev, now],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((task_id, owner_dev, assigned)) = task_row else {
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
                 SET state = ?1,
                     finished_at = CASE WHEN ?1 = 'cancelled' THEN ?2 ELSE finished_at END,
                     error_code = CASE WHEN ?1 = 'cancelled' THEN 'E_CANCELLED' ELSE error_code END
                 WHERE id = ?3 AND state IN ('waiting_user', 'paused')",
                params![next_task_state, now, task_id],
            )?;
            if !approve {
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
                     VALUES (?1, 'agent', 'text', '管理员已拒绝高风险操作，任务已取消。', ?2, ?3)",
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
            tx.execute("INSERT INTO audit_logs(user_id,device_id,action,detail_json,created_at)
                VALUES(?1,?2,'task.confirm',json_object('task_id',?3,'confirmation_id',?4,'decision',?5),?6)",
                params![user_id,dev,task_id,cid,decision,now])?;
            crate::workbench::events::record_change_in_tx(tx, &owner_dev)?;
            if owner_dev != dev {
                crate::workbench::events::record_change_in_tx(tx, &dev)?;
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
         AND (expires_at<=?1 OR (?2 AND source IN ('brain','chat')) OR (state='cancelling' AND cancel_at<=?1-30000))")?;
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
            withdraw(
                tx,
                &dev,
                &TaskControl {
                    task_id: id.clone(),
                    force: false,
                },
            )?;
        }
        tx.execute("UPDATE tasks SET state=?1,error_code=?2,step_name=?3,finished_at=?4,stalled=0,control='' WHERE id=?5",params![next,code,detail,now,id])?;
        append_task_event_in_tx(tx, &id, "finish", "任务结束", next, detail, 0, 0, now)?;
        crate::workbench::events::record_change_in_tx(tx, &dev)?;
        devices.insert(dev);
    }
    tx.execute("UPDATE confirmations SET decision='cancelled',decided_at=?1 WHERE decision='pending'
         AND NOT EXISTS(SELECT 1 FROM tasks WHERE id=confirmations.task_id AND state='waiting_user')",[now])?;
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
