//! Only the controller retries connections. Commands, terminal input and file
//! mutations are never replayed, even if a transport dies before its reply.
use gh_protocol::{now_unix_ms, SshSessionPhase as Phase, E_SSH_KEEPALIVE_TIMEOUT};
use rusqlite::params;

use super::ssh::SshError;
use super::ssh_session::{connect_locked, retire_ssh_transport};
use super::ssh_session_models::SshTransportMode;
use crate::http::session::AppState;

pub(super) fn retry_deadline(now: i64, count: i64) -> i64 {
    let delay = match count {
        0 | 1 => 1,
        2 => 2,
        3 => 5,
        4 => 10,
        5 => 30,
        _ => 60,
    };
    now + delay * 1000 + i64::from(rand::random::<u16>() % 501)
}

async fn expire(state: &AppState, id: String, generation: u64) -> Result<(), SshError> {
    let _operation = state.ssh_sessions.lock_device(&id).await;
    if !state.ssh_sessions.get(&id).is_some_and(|r| {
        r.generation == generation && matches!(r.phase, Phase::Connecting | Phase::Authenticating)
    }) {
        return Ok(());
    }
    retire_ssh_transport(state, &id).await;
    record_outage(state, &id, E_SSH_KEEPALIVE_TIMEOUT).await
}

pub(super) async fn record_outage(
    state: &AppState,
    id: &str,
    reason: &'static str,
) -> Result<(), SshError> {
    let device = id.to_owned();
    state
        .stores
        .main
        .write(move |tx| {
            let now = now_unix_ms();
            let count = tx
                .query_row(
                    "SELECT retry_count FROM device_ssh_credentials WHERE device_id=?1",
                    [&device],
                    |r| r.get::<_, i64>(0),
                )?
                .saturating_add(1);
            tx.execute(
                "UPDATE device_ssh_credentials SET enabled=0,sftp_available=NULL,last_error=?2,updated_at=?3,
                    retry_count=CASE WHEN keep_connected=1 THEN ?4 ELSE 0 END,
                    retry_at=CASE WHEN keep_connected=1 THEN ?5 ELSE 0 END WHERE device_id=?1",
                params![
                    device,
                    reason,
                    now,
                    count,
                    retry_deadline(now, count)
                ],
            )?;
            tx.execute(
                "UPDATE devices SET conn_state='offline' WHERE id=?1",
                [&device],
            )?;
            crate::workbench::events::record_change_in_tx(tx, &device)?;
            Ok(())
        })
        .await?;
    state.events.device_changed(id.to_owned());
    Ok(())
}

pub(crate) async fn maintain(state: &AppState) -> Result<(), SshError> {
    let now = now_unix_ms();
    let expired = state
        .ssh_sessions
        .sessions
        .read()
        .expect("SSH sessions")
        .values()
        .filter(|r| {
            matches!(r.mode, SshTransportMode::HostAgent { .. })
                && matches!(r.phase, Phase::Connecting | Phase::Authenticating)
                && now.saturating_sub(r.connected_at) >= 40_000
        })
        .map(|r| (r.device_id.clone(), r.generation))
        .collect::<Vec<_>>();
    for (id, generation) in expired {
        if let Err(e) = expire(state, id, generation).await {
            tracing::warn!(error = %e, "could not expire pending SSH attempt");
        }
    }

    let due = state
        .stores
        .main
        .read(move |db| {
            let mut stmt = db.prepare(
                "SELECT s.device_id,s.host_agent_id FROM device_ssh_credentials s
             JOIN devices host ON host.id=s.host_agent_id
             JOIN device_credentials hc ON hc.device_id=host.id AND hc.revoked_at IS NULL
             JOIN device_credentials c ON c.device_id=s.device_id AND c.revoked_at IS NULL
             WHERE s.keep_connected=1 AND s.enabled=0 AND s.host_agent_id IS NOT NULL
               AND s.host_key_fp<>'' AND s.retry_at<=?1 AND host.conn_state IN ('online','unstable')
             ORDER BY s.retry_at, s.device_id",
            )?;
            let rows = stmt.query_map([now], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        })
        .await?;
    let mut budget = 8;
    for (id, host) in due {
        if state.hub.get_peer(&host).is_none() {
            continue;
        }
        let _operation = state.ssh_sessions.lock_device(&id).await;
        if state
            .ssh_sessions
            .get(&id)
            .is_some_and(|s| s.phase != Phase::Reconnecting)
        {
            continue;
        }
        if let Err(SshError::Db(error)) = connect_locked(state, &id, None).await {
            tracing::warn!(device_id = %id, %error, "could not persist SSH recovery attempt");
        }
        budget -= 1;
        if budget == 0 {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn bounded_retry_backoff_includes_jitter() {
        for (i, delay) in [1, 2, 5, 10, 30, 60, 60].into_iter().enumerate() {
            let at = super::retry_deadline(0, i as i64 + 1);
            assert!((delay * 1000..=delay * 1000 + 500).contains(&at));
        }
    }
}
