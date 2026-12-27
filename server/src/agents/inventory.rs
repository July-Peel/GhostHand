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
            "UPDATE device_ssh_credentials SET enabled = 0, sftp_available=NULL, retry_at=0, last_error = '' WHERE enabled = 1 OR keep_connected=1",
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
) -> rusqlite::Result<Vec<gh_protocol::TaskControl>> {
    use crate::workbench::{reports::append_task_event_in_tx, tasks::replace_pending_commands};
    let mut deferred = Vec::new();
    use rusqlite::{params, OptionalExtension};
    if !hello.fresh {
        // Cross-device MCP calls have no persistent task on the target. Their
        // waiter belonged to the previous connection. Preserve sequence numbers
        // while withdrawing even assignments the old peer never acknowledged.
        tx.execute(
            "UPDATE outbox SET envelope_json=json_set(envelope_json,
                '$.type','task.cancel',
                '$.payload',json_object('task_id',json_extract(envelope_json,'$.payload.task_id')))
             WHERE device_id=?1
               AND json_extract(envelope_json,'$.type') IN ('task.assign','mcp.tool_call')
               AND NOT EXISTS(SELECT 1 FROM tasks t WHERE t.device_id=?1
                   AND t.id=json_extract(outbox.envelope_json,'$.payload.task_id'))",
            [device],
        )?;
    }
    if !hello.fresh && !hello.task_inventory {
        return Ok(deferred);
    }
    let valid = |id: &str| {
        id.len() == 34
            && id.strip_prefix("t_").is_some_and(|s| {
                s.bytes()
                    .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
            })
    };
    let mut ids = std::collections::HashSet::new();
    if hello.last_ack > i64::MAX as u64
        || hello.running_tasks.len() > 32
        || hello.pending_task_results.len() > 2048
        || hello.running_tasks.iter().any(|t| {
            !valid(&t.task_id)
                || !ids.insert(t.task_id.clone())
                || matches!(
                    t.state,
                    gh_protocol::TaskState::Cancelled
                        | gh_protocol::TaskState::Expired
                        | gh_protocol::TaskState::Failed
                        | gh_protocol::TaskState::Succeeded
                        | gh_protocol::TaskState::Unknown
                )
        })
        || hello
            .pending_task_results
            .iter()
            .any(|id| !valid(id) || !ids.insert(id.clone()))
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
        let incomplete = tx.execute(
            "UPDATE brain_calls SET result_json=json_object('task_id',task_id,'call_id',id,'error','E_EXTERNAL_UNKNOWN')
             WHERE task_id=?1 AND result_json IS NULL",
            [&id],
        )?;
        let (state, code) =
            if incomplete > 0 || matches!(prev.as_str(), "running" | "paused" | "waiting_user") {
                ("unknown", "E_EXTERNAL_UNKNOWN")
            } else if prev == "cancelling" {
                ("cancelled", "E_CANCELLED")
            } else {
                ("failed", "E_INTERNAL")
            };
        let detail = "节点重连后已丢失任务上下文，请核对执行结果。";
        if !hello.fresh {
            // The peer no longer knows this task. Suppress stale commands in
            // place without consuming a new sequence or a free outbox slot.
            replace_pending_commands(
                tx,
                device,
                &gh_protocol::TaskControl {
                    task_id: id.clone(),
                    force: false,
                },
            )?;
        }
        tx.execute("UPDATE tasks SET state=?1,error_code=?2,step_name=?3,finished_at=?4,control='',stalled=0 WHERE id=?5",params![state,code,detail,now,id])?;
        crate::workbench::reports::finish_active_step(tx, &id, state, now)?;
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
        // The controller may have purged a task while its device was offline.
        // Never allow an unowned assignment to continue after inventory reconciliation.
        let (state, control) = row.unwrap_or_else(|| ("unknown".to_owned(), String::new()));
        if matches!(
            state.as_str(),
            "cancelled" | "cancelling" | "expired" | "succeeded" | "failed" | "unknown"
        ) {
            let ctrl = gh_protocol::TaskControl {
                task_id: id.clone(),
                force: control == "force",
            };
            let replaced = replace_pending_commands(tx, device, &ctrl)?;
            if replaced == 0 {
                let queued=tx.query_row("SELECT EXISTS(SELECT 1 FROM outbox WHERE device_id=?1 AND
                    json_extract(envelope_json,'$.payload.task_id')=?2 AND json_extract(envelope_json,'$.type') IN ('task.cancel','mcp.task_finish'))",
                    params![device,id],|r|r.get::<_,bool>(0))?;
                if !queued {
                    if !queue_cancel(tx, device, &ctrl)? {
                        deferred.push(ctrl);
                    }
                }
            }
        } else {
            tx.execute(
                "UPDATE tasks SET stalled=0,last_heartbeat_at=?1 WHERE id=?2",
                params![now, id],
            )?;
        }
    }
    Ok(deferred)
}

fn queue_cancel(
    tx: &rusqlite::Transaction<'_>,
    device: &str,
    ctrl: &gh_protocol::TaskControl,
) -> rusqlite::Result<bool> {
    match super::outbox::enqueue_outbox_in_tx(
        tx,
        device,
        gh_protocol::MessageType::TaskCancel,
        ctrl,
    ) {
        Ok(_) => Ok(true),
        Err(rusqlite::Error::InvalidParameterName(name)) if name == "E_BUSY:outbox" => Ok(false),
        Err(err) => Err(err),
    }
}

/// A full queue must be allowed to reconnect and receive ACKs. Only retry
/// cancellations from this connection's bounded inventory, never old actions.
pub(crate) async fn retry_cancellations(
    main: &SqliteStore,
    device: &str,
    conn_gen: u64,
    deferred: &mut Vec<gh_protocol::TaskControl>,
) -> Result<(), DbError> {
    if deferred.is_empty() {
        return Ok(());
    }
    let dev = device.to_owned();
    let pending = deferred.clone();
    let queued = main
        .write(move |tx| {
            let current: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM devices WHERE id=?1 AND conn_gen=?2)",
                rusqlite::params![dev, conn_gen],
                |r| r.get(0),
            )?;
            if !current {
                return Err(rusqlite::Error::QueryReturnedNoRows);
            }
            let mut queued = 0;
            for ctrl in pending {
                if !queue_cancel(tx, &dev, &ctrl)? {
                    break;
                }
                queued += 1;
            }
            Ok(queued)
        })
        .await?;
    deferred.drain(..queued);
    Ok(())
}
