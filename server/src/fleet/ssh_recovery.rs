//! Only the controller retries connections. Commands, terminal input and file
//! mutations are never replayed, even if a transport dies before its reply.
use std::time::{Duration, Instant};

use gh_protocol::{now_unix_ms, SshSessionPhase as Phase, E_SSH_KEEPALIVE_TIMEOUT};
use rusqlite::params;

use super::ssh::SshError;
use super::ssh_session::{connect_locked, disconnect_locked, retire_ssh_transport};
use super::ssh_session_models::{SshSessionRecord, SshTransportMode};
use crate::http::session::AppState;

const SSH_IDLE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

fn idle(rec: &SshSessionRecord, now: Instant) -> bool {
    rec.phase == Phase::Ready
        && rec.in_flight == 0
        && now.saturating_duration_since(rec.last_activity) >= SSH_IDLE_TIMEOUT
}

async fn disconnect_idle(
    state: &AppState,
    id: &str,
    generation: u64,
    scan_time: Instant,
) -> Result<(), SshError> {
    let _operation = state.ssh_sessions.lock_device(id).await;
    // Activity or a replacement session may have arrived since the scan.
    if state
        .ssh_sessions
        .get(id)
        .is_some_and(|r| r.generation == generation && idle(&r, scan_time))
    {
        disconnect_locked(state, id, None).await?;
    }
    Ok(())
}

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

async fn expire_sessions(state: &AppState, now: i64, scan_time: Instant) {
    let expired = state
        .ssh_sessions
        .sessions
        .read()
        .expect("SSH sessions")
        .values()
        .filter(|r| {
            idle(r, scan_time)
                || (matches!(r.mode, SshTransportMode::HostAgent { .. })
                    && matches!(r.phase, Phase::Connecting | Phase::Authenticating)
                    && now.saturating_sub(r.connected_at) >= 40_000)
        })
        .map(|r| (r.device_id.clone(), r.generation, r.phase))
        .collect::<Vec<_>>();
    for (id, generation, phase) in expired {
        if phase == Phase::Ready {
            if let Err(e) = disconnect_idle(state, &id, generation, scan_time).await {
                tracing::warn!(device_id = %id, error = %e, "could not disconnect idle SSH session");
            }
        } else if let Err(e) = expire(state, id, generation).await {
            tracing::warn!(error = %e, "could not expire pending SSH attempt");
        }
    }
}

pub(crate) async fn maintain(state: &AppState) -> Result<(), SshError> {
    let now = now_unix_ms();
    expire_sessions(state, now, Instant::now()).await;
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
    use super::*;
    use crate::fleet::{create_ssh_device, get_ssh_status, CreateSshInput, SshSessionManager};

    fn ready(id: &str, generation: u64) -> SshSessionRecord {
        SshSessionRecord {
            device_id: id.into(),
            generation,
            phase: Phase::Ready,
            host: "test.invalid".into(),
            port: 22,
            username: "test".into(),
            auth_kind: "password".into(),
            known_host_line: String::new(),
            mode: SshTransportMode::Direct,
            host_key_fp: "test-pin".into(),
            os_version: String::new(),
            arch: String::new(),
            connected_at: now_unix_ms(),
            last_activity: Instant::now(),
            in_flight: 0,
            cancelled: Default::default(),
        }
    }

    #[tokio::test]
    async fn only_activity_on_the_current_ready_session_resets_idle_time() {
        let sessions = SshSessionManager::new();
        let mut rec = ready("a", 1);
        let deadline = rec.last_activity + Duration::from_secs(600);
        assert!(!idle(&rec, deadline - Duration::from_millis(1)));
        assert!(idle(&rec, deadline));
        rec.phase = Phase::AwaitingHostKey;
        assert!(!idle(&rec, deadline));
        rec.phase = Phase::Ready;
        sessions.insert(rec);
        assert!(!sessions.terminal_activity("a", 2).await);
        assert!(idle(&sessions.get("a").unwrap(), deadline));

        let before_input = Instant::now();
        assert!(sessions.terminal_activity("a", 1).await);
        assert!(sessions.get("a").unwrap().last_activity >= before_input);
        let first = sessions.begin_operation("a", 1).await.unwrap();
        let second = sessions.begin_operation("a", 1).await.unwrap();
        drop(first);
        assert!(!idle(
            &sessions.get("a").unwrap(),
            Instant::now() + SSH_IDLE_TIMEOUT
        ));
        let before_finish = Instant::now();
        drop(second);
        let finished = sessions.get("a").unwrap();
        assert!(finished.last_activity >= before_finish);
        assert!(idle(&finished, finished.last_activity + SSH_IDLE_TIMEOUT));

        let old = sessions.begin_operation("a", 1).await.unwrap();
        let replacement = ready("a", 2);
        let start = replacement.last_activity;
        sessions.insert(replacement);
        drop(old);
        assert_eq!(sessions.get("a").unwrap().last_activity, start);
    }

    #[tokio::test]
    async fn idle_disconnect_releases_sessions_and_clears_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let (state, _) = crate::init_app(crate::config::ServerConfig::for_test(dir.path().into()))
            .await
            .unwrap();
        let db = &state.stores.main;
        let id = create_ssh_device(
            db,
            &state.cipher,
            CreateSshInput {
                name: "test".into(),
                group: String::new(),
                host: "test.invalid".into(),
                port: 22,
                username: "test".into(),
                auth_kind: "password".into(),
                secret: "test-only".into(),
                host_agent_id: String::new(),
            },
        )
        .await
        .unwrap()
        .device_id;
        let dev = id.clone();
        db.write(move |tx| {
            tx.execute("UPDATE devices SET conn_state='online' WHERE id=?1", [&dev])?;
            tx.execute(
                "UPDATE device_ssh_credentials SET enabled=1,keep_connected=1,
                retry_count=1,retry_at=42,sftp_available=1 WHERE device_id=?1",
                [&dev],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        let mut relay = ready(&id, 2);
        relay.mode = SshTransportMode::HostAgent {
            host_agent_id: "relay".into(),
            host_conn_gen: 1,
            attempt_id: "attempt".into(),
        };
        let direct = ready("direct", 3);
        let cancelled = direct.cancelled.clone();
        let scan = direct.last_activity + SSH_IDLE_TIMEOUT;
        state.ssh_sessions.insert(relay);
        state.ssh_sessions.insert(direct);
        state.ssh_sessions.sftp_slot("direct");
        disconnect_idle(&state, &id, 1, scan).await.unwrap();
        assert!(state.ssh_sessions.get(&id).is_some());
        let active = state.ssh_sessions.begin_operation(&id, 2).await.unwrap();
        expire_sessions(&state, now_unix_ms(), scan).await;
        assert!(cancelled.is_cancelled());
        assert!(state.ssh_sessions.sftp_sessions.read().unwrap().is_empty());
        assert!(get_ssh_status(db, &id).await.unwrap().enabled);
        drop(active);
        disconnect_idle(&state, &id, 2, Instant::now())
            .await
            .unwrap();
        assert!(state.ssh_sessions.get(&id).is_some());
        expire_sessions(&state, now_unix_ms(), Instant::now() + SSH_IDLE_TIMEOUT).await;
        assert!(state.ssh_sessions.get(&id).is_none());
        let status = get_ssh_status(db, &id).await.unwrap();
        assert!(!status.enabled && !status.keep_connected);
        assert_eq!(
            (status.retry_count, status.retry_at, status.sftp_available),
            (0, 0, None)
        );
        let logged = db
            .read(move |db| {
                db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM audit_logs a JOIN devices d ON d.id=a.device_id
             WHERE d.id=?1 AND d.conn_state='offline' AND a.action='ssh.disconnect'
             AND a.user_id IS NULL AND json_extract(a.detail_json,'$.reason')='idle_timeout')",
                    [id],
                    |r| r.get::<_, bool>(0),
                )
            })
            .await
            .unwrap();
        assert!(logged);
    }

    #[test]
    fn bounded_retry_backoff_includes_jitter() {
        for (i, delay) in [1, 2, 5, 10, 30, 60, 60].into_iter().enumerate() {
            let at = super::retry_deadline(0, i as i64 + 1);
            assert!((delay * 1000..=delay * 1000 + 500).contains(&at));
        }
    }
}
