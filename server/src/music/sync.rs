//! Audio configuration is reconciled on reconnect, user actions are never replayed.
use super::{sources::desired_bundle, tts::effective_in_db};
use crate::agents::AgentHub;
use crate::db::{DbError, SqliteStore};
use gh_protocol::{new_id, now_unix_ms, MessageType, MusicSourceSyncPayload};
use rusqlite::params;

pub(crate) async fn sync_sources(
    main: &SqliteStore,
    hub: &AgentHub,
    device: &str,
    reported_hash: Option<(u64, &str)>,
) -> Result<bool, DbError> {
    let peer = hub.get_peer(device).filter(|p| p.music_engine_ready);
    if let Some((generation, _)) = reported_hash {
        if peer.as_ref().map(|p| p.conn_gen) != Some(generation) {
            return Ok(false);
        }
    }
    let _push = if let Some(p) = &peer {
        let lock = p.source_push.clone().lock_owned().await;
        if !hub
            .get_peer(device)
            .is_some_and(|current| current.conn_gen == p.conn_gen)
        {
            return Ok(false);
        }
        Some(lock)
    } else {
        None
    };
    let online = peer.is_some();
    let dev = device.to_owned();
    let generation = peer.as_ref().map(|p| p.conn_gen);
    let reported = reported_hash.map(|(_, hash)| hash.to_owned());
    let payload = main.write(move |tx| {
        if !eligible(tx, &dev, generation)? { return Ok(None); }
        let (bundle_hash, sources) = desired_bundle(tx, &dev)?;
        if let Some(reported) = reported {
            let tracked: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM device_music_sync_state WHERE device_id=?1)",
                [&dev], |r| r.get(0),
            )?;
            // Unmanaged devices may have their own local sources.
            if !tracked && sources.is_empty() {
                return Ok(None);
            }
            if reported == bundle_hash && tracked {
                let matched: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM device_music_sync_state
                     WHERE device_id=?1 AND desired_bundle_hash=?2 AND applied_bundle_hash=?2
                     AND sync_state IN ('synced','partial'))",
                    params![dev, bundle_hash], |r| r.get(0),
                )?;
                if matched { return Ok(None); }
            }
        }
        let operation_id = new_id();
        let manifest = serde_json::to_string(&sources).map_err(|_| rusqlite::Error::InvalidQuery)?;
        tx.execute(
            "INSERT INTO device_music_sync_state(
                device_id, desired_bundle_hash, sync_state, last_operation_id, pushed_at, updated_at, desired_sources_json
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6)
             ON CONFLICT(device_id) DO UPDATE SET
                desired_bundle_hash=excluded.desired_bundle_hash, sync_state=excluded.sync_state,
                last_operation_id=excluded.last_operation_id, pushed_at=excluded.pushed_at,
                updated_at=excluded.updated_at, desired_sources_json=excluded.desired_sources_json,
                last_sync_detail=''",
            params![dev, bundle_hash, if online {"pushing"} else {"pending_offline"}, operation_id, now_unix_ms(), manifest],
        )?;
        Ok(Some(MusicSourceSyncPayload {
            operation_id, bundle_hash, sources, proxy_url: String::new(), allowed_hosts: Vec::new(),
        }))
    }).await?;
    let (Some(peer), Some(mut payload)) = (peer, payload) else {
        return Ok(false);
    };
    {
        let mut tickets = peer.script_tickets.lock().await;
        tickets.clear();
        if payload
            .sources
            .iter()
            .map(|s| s.script.len())
            .sum::<usize>()
            > 1 << 20
        {
            let expires = (now_unix_ms() / 1000 + 600).to_string();
            for item in &mut payload.sources {
                let nonce = gh_protocol::new_token();
                let sig = hub.agent_keys.sign_audio_script_ticket(
                    device,
                    &item.id,
                    &item.sha256,
                    &payload.operation_id,
                    &nonce,
                    &expires,
                );
                item.fetch_url=format!("/api/agent/music/sources/{}?sha256={}&operation={}&nonce={}&expires={}&signature={}",
                    item.id,item.sha256,payload.operation_id,nonce,expires,sig);
                item.script.clear();
                tickets.insert(nonce);
            }
        }
    }
    if matches!(
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            peer.send_zero_seq(MessageType::MusicSourceSync, &payload)
        )
        .await,
        Ok(Ok(()))
    ) {
        return Ok(true);
    }
    peer.script_tickets.lock().await.clear();
    main.write(move |tx| {
        tx.execute(
            "UPDATE device_music_sync_state SET sync_state='pending_offline'
             WHERE device_id=?1 AND last_operation_id=?2 AND sync_state='pushing'",
            params![peer.device_id, payload.operation_id],
        )
    })
    .await?;
    Ok(false)
}

pub(crate) fn eligible(
    conn: &rusqlite::Connection,
    device: &str,
    generation: Option<u64>,
) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM devices d JOIN device_credentials c ON c.device_id=d.id
         WHERE d.id=?1 AND d.is_demo=0 AND d.platform IN ('windows','android') AND c.revoked_at IS NULL
         AND NOT EXISTS(SELECT 1 FROM device_ssh_credentials WHERE device_id=d.id)
         AND (?2 IS NULL OR (d.conn_gen=?2 AND d.conn_state<>'offline')))",
        params![device,generation], |row| row.get(0),
    )
}

pub(crate) fn bounded_detail(raw: &str) -> String {
    let detail: String = raw
        .trim()
        .chars()
        .filter(|ch| !ch.is_control() || matches!(*ch, '\n' | '\t'))
        .take(1024)
        .collect();
    if detail.is_empty() && !raw.is_empty() {
        "同步错误".into()
    } else {
        detail
    }
}

pub(crate) async fn sync_tts(
    main: &SqliteStore,
    hub: &AgentHub,
    device: &str,
    reported: Option<(u64, &str)>,
) -> Result<(), DbError> {
    let Some(peer) = hub.get_peer(device).filter(|p| p.tts_ready) else {
        return Ok(());
    };
    let generation = peer.conn_gen;
    if reported.is_some_and(|(g, _)| g != generation) {
        return Ok(());
    }
    let _push = peer.tts_push.lock().await;
    let dev = device.to_owned();
    let hash = reported.map(|(_, h)| h.to_owned());
    let cfg = main
        .read(move |conn| {
            let tx = conn.unchecked_transaction()?;
            if !eligible(&tx, &dev, Some(generation))? {
                return Ok(None);
            }
            let cfg = effective_in_db(&tx, &dev)?;
            if hash.as_ref() == Some(&cfg.config_sha256)
                && tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM device_tts_sync_state
             WHERE device_id=?1 AND config_sha256=?2 AND error='')",
                    params![dev, cfg.config_sha256],
                    |r| r.get::<_, bool>(0),
                )?
            {
                return Ok(None);
            }
            Ok(Some(cfg))
        })
        .await?;
    let Some(cfg) = cfg else {
        return Ok(());
    };
    if hub.get_peer(device).map(|p| p.conn_gen) != Some(generation) {
        return Ok(());
    }
    if !matches!(
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            peer.send_zero_seq(MessageType::TtsConfigSync, &cfg)
        )
        .await,
        Ok(Ok(()))
    ) {
        tracing::warn!(device, "TTS configuration will be retried on reconnect");
    }
    Ok(())
}
