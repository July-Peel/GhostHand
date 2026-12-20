//! Startup inventory recovery (Stage 3 §6: skipped in `read_only_verify` mode).

use crate::db::{DbError, SqliteStore};

pub const FREE_CHAT_DEVICE_ID: &str = "__chat__";

/// Clean transient session state on normal controller startup, matching Go `agents.New`.
pub async fn run_startup_recovery(main: &SqliteStore) -> Result<(), DbError> {
    main.write(|tx| {
        crate::music::MusicRequestService::interrupt_in_tx(tx, None, gh_protocol::now_unix_ms())?;
        tx.execute("UPDATE music_sources SET verify_status='failed',verify_summary='服务重启中断了音源验证。',verify_generation='' WHERE verify_status='running'",[])?;
        crate::workbench::tasks::sweep_in_tx(tx,true,gh_protocol::now_unix_ms())?;
        tx.execute("DELETE FROM device_sessions", [])?;
        tx.execute(
            "UPDATE devices SET conn_state = 'offline'
             WHERE id <> ?1 AND is_demo = 0 AND conn_state IN ('online', 'unstable')",
            [FREE_CHAT_DEVICE_ID],
        )?;
        tx.execute(
            "UPDATE device_ssh_credentials SET enabled = 0, last_error = '' WHERE enabled = 1",
            [],
        )?;
        tx.execute(
            "UPDATE tasks SET state = 'queued'
             WHERE state = 'dispatched'
               AND assign_seq > (SELECT controller_ack FROM devices WHERE id = tasks.device_id)",
            [],
        )?;
        Ok(())
    })
    .await
}

/// Reconcile only assignments acknowledged by the peer. Unacknowledged
/// results are replayed from its journal after the welcome frame.
pub(crate) fn reconcile_tasks(
    tx: &rusqlite::Transaction<'_>,
    device: &str,
    hello: &gh_protocol::HelloPayload,
    now: i64,
) -> rusqlite::Result<()> {
    use crate::workbench::{reports::append_task_event_in_tx, tasks::withdraw};
    use rusqlite::{params, OptionalExtension};
    if !hello.fresh && !hello.task_inventory {
        return Ok(());
    }
    let valid = |id: &str| {
        id.len() == 34
            && id.strip_prefix("t_").is_some_and(|s| {
                s.bytes()
                    .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
            })
    };
    if hello.last_ack > i64::MAX as u64
        || hello.running_tasks.len() > 32
        || hello.pending_task_results.len() > 2048
        || hello.running_tasks.iter().any(|t| !valid(&t.task_id))
        || hello.pending_task_results.iter().any(|id| !valid(id))
    {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let mut stmt=tx.prepare("SELECT id,state FROM tasks WHERE device_id=?1 AND assign_seq IS NOT NULL
        AND (?2 OR assign_seq<=?3) AND state IN ('queued','dispatched','running','paused','waiting_user','cancelling')")?;
    let rows = stmt
        .query_map(params![device, hello.fresh, hello.last_ack], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);
    for (id, prev) in rows {
        if !hello.fresh
            && (hello.running_tasks.iter().any(|t| t.task_id == id)
                || hello.pending_task_results.contains(&id))
        {
            continue;
        }
        let (state, code) = if prev == "cancelling" {
            ("cancelled", "E_CANCELLED")
        } else {
            ("failed", "E_INTERNAL")
        };
        let detail = "节点重连后已丢失任务上下文，请核对执行结果。";
        if !hello.fresh {
            withdraw(
                tx,
                device,
                &gh_protocol::TaskControl {
                    task_id: id.clone(),
                    force: false,
                },
            )?;
        }
        tx.execute("UPDATE tasks SET state=?1,error_code=?2,step_name=?3,finished_at=?4,control='',stalled=0 WHERE id=?5",params![state,code,detail,now,id])?;
        tx.execute("UPDATE confirmations SET decision='cancelled',decided_at=?1 WHERE task_id=?2 AND decision='pending'",params![now,id])?;
        append_task_event_in_tx(
            tx,
            &id,
            "reconnect",
            "任务上下文丢失",
            state,
            detail,
            0,
            0,
            now,
        )?;
        crate::workbench::events::record_change_in_tx(tx, device)?;
    }
    for t in &hello.running_tasks {
        let id = &t.task_id;
        let row = tx
            .query_row(
                "SELECT state,control FROM tasks WHERE device_id=?1 AND id=?2",
                params![device, id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?;
        let Some((state, control)) = row else {
            continue;
        };
        if matches!(
            state.as_str(),
            "cancelled" | "cancelling" | "expired" | "succeeded" | "failed" | "unknown"
        ) {
            let queued=tx.query_row("SELECT EXISTS(SELECT 1 FROM outbox WHERE device_id=?1 AND
                json_extract(envelope_json,'$.payload.task_id')=?2 AND json_extract(envelope_json,'$.type') IN ('task.cancel','mcp.task_finish'))",
                params![device,id],|r|r.get::<_,bool>(0))?;
            if !queued {
                withdraw(
                    tx,
                    device,
                    &gh_protocol::TaskControl {
                        task_id: id.clone(),
                        force: control == "force",
                    },
                )?;
            }
        } else {
            tx.execute(
                "UPDATE tasks SET stalled=0,last_heartbeat_at=?1 WHERE id=?2",
                params![now, id],
            )?;
        }
    }
    Ok(())
}
