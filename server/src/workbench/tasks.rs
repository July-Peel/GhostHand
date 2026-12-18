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
            let n = tx.execute(
                "UPDATE devices SET auto_approve = ?1 WHERE id = ?2",
                params![auto_approve as i64, dev],
            )?;
            if n > 0 {
                let detail = serde_json::json!({ "auto_approve": auto_approve }).to_string();
                tx.execute(
                    "INSERT INTO audit_logs(user_id, device_id, action, detail_json, created_at)
                     VALUES (?1, ?2, 'device.policy', ?3, ?4)",
                    params![user_id, dev, detail, now],
                )?;
            }
            Ok(n > 0)
        })
        .await?;
    Ok(changed)
}

/// 按合法状态迁移前置条件更新任务控制状态，并在同事务内向 `outbox` 写入 `task.pause`/`task.resume`/`task.cancel` 控制帧。
pub async fn control_task(
    main: &SqliteStore,
    device_id: &str,
    task_id: &str,
    action: &str,
) -> Result<bool, DbError> {
    let (next_state, allowed_prev_sql, wire_ctrl): (&str, &str, Option<(MessageType, bool)>) =
        match action {
            "pause" => ("paused", "('running')", Some((MessageType::TaskPause, false))),
            "resume" => ("running", "('paused')", Some((MessageType::TaskResume, false))),
            "cancel" => (
                "cancelling",
                "('queued','dispatched','running','paused','waiting_user')",
                Some((MessageType::TaskCancel, false)),
            ),
            "force" => (
                "cancelled",
                "('queued','dispatched','running','paused','waiting_user','cancelling')",
                Some((MessageType::TaskCancel, true)),
            ),
            "retry" => ("queued", "('failed','cancelled','expired')", None),
            _ => return Ok(false),
        };
    let dev = device_id.to_owned();
    let tid = task_id.to_owned();
    let st = next_state.to_owned();
    let now = now_unix_ms();
    let sql = format!(
        "UPDATE tasks
         SET state = ?1,
             control = ?2,
             finished_at = CASE WHEN ?1 = 'cancelled' THEN ?3 ELSE finished_at END
         WHERE id = ?4 AND device_id = ?5 AND state IN {allowed_prev_sql}"
    );
    let act = action.to_owned();
    main.write(move |tx| {
        let n = tx.execute(&sql, params![st, act, now, tid, dev])?;
        if n > 0 {
            if let Some((msg_type, force)) = wire_ctrl {
                let ctrl = TaskControl {
                    task_id: tid.clone(),
                    force,
                };
                let _ = enqueue_outbox_in_tx(tx, &dev, msg_type, &ctrl);
            }
            let _ = append_task_event_in_tx(
                tx,
                &tid,
                "control",
                "人工控制",
                &st,
                &format!("管理员执行操作：{act}"),
                0,
                0,
                now,
            );
            tx.execute(
                "INSERT INTO browser_events(device_id) VALUES (?1)",
                params![dev],
            )?;
        }
        Ok(n > 0)
    })
    .await
}

/// 写入管理员对高风险操作的确认/拒绝决策，并同步推进父任务状态以便等待中的大脑恢复执行。
pub async fn decide_confirmation(
    main: &SqliteStore,
    device_id: &str,
    confirmation_id: &str,
    approve: bool,
) -> Result<bool, DbError> {
    let dev = device_id.to_owned();
    let cid = confirmation_id.to_owned();
    let decision = if approve { "approved" } else { "denied" };
    let now = now_unix_ms();
    main.write(move |tx| {
        let task_id_opt: Option<String> = tx
            .query_row(
                "SELECT task_id FROM confirmations
                 WHERE id = ?1 AND decision = 'pending'
                   AND (target_device_id = ?2 OR task_id IN (SELECT id FROM tasks WHERE device_id = ?2))",
                params![cid, dev],
                |r| r.get(0),
            )
            .optional()?;
        let Some(task_id) = task_id_opt else {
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
                     finished_at = CASE WHEN ?1 = 'cancelled' THEN ?2 ELSE finished_at END
                 WHERE id = ?3 AND state = 'waiting_user'",
                params![next_task_state, now, task_id],
            )?;
            let _ = append_task_event_in_tx(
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
            );
            tx.execute(
                "INSERT INTO browser_events(device_id) VALUES (?1)",
                params![dev],
            )?;
        }
        Ok(n > 0)
    })
    .await
}
