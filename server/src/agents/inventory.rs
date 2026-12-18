//! Startup inventory recovery (Stage 3 §6: skipped in `read_only_verify` mode).

use crate::db::{DbError, SqliteStore};

pub const FREE_CHAT_DEVICE_ID: &str = "__chat__";

/// Clean transient session state on normal controller startup, matching Go `agents.New`.
pub async fn run_startup_recovery(main: &SqliteStore) -> Result<(), DbError> {
    main.write(|tx| {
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
