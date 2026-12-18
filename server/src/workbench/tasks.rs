//! Task controls, confirmation decisions, and device auto-approve policy.

use gh_protocol::now_unix_ms;
use rusqlite::params;

use crate::db::{DbError, SqliteStore};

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

/// 按合法状态迁移前置条件更新任务控制状态（禁止盲覆终态，D1 修复）。
pub async fn control_task(
    main: &SqliteStore,
    device_id: &str,
    task_id: &str,
    action: &str,
) -> Result<bool, DbError> {
    let (next_state, allowed_prev_sql): (&str, &str) = match action {
        "pause" => ("paused", "('running')"),
        "resume" => ("running", "('paused')"),
        "cancel" => ("cancelling", "('queued','dispatched','running','paused','waiting_user')"),
        "force" => ("cancelled", "('queued','dispatched','running','paused','waiting_user','cancelling')"),
        "retry" => ("queued", "('failed','cancelled','expired')"),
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
        Ok(n > 0)
    })
    .await
}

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
        let n = tx.execute(
            "UPDATE confirmations SET decision = ?1, decided_at = ?2
             WHERE id = ?3 AND decision = 'pending'
               AND (target_device_id = ?4 OR task_id IN (SELECT id FROM tasks WHERE device_id = ?4))",
            params![decision, now, cid, dev],
        )?;
        Ok(n > 0)
    })
    .await
}
