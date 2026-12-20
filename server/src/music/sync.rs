//! Audio configuration is reconciled on reconnect, user actions are never replayed.
use super::{load_effective_tts_config, sources::desired_bundle};
use crate::agents::AgentHub;
use crate::db::{DbError, SqliteStore};
use gh_protocol::{new_id, now_unix_ms, MessageType, MusicSourceSyncPayload};
use rusqlite::params;

pub(crate) async fn sync_sources(
    main: &SqliteStore,
    hub: &AgentHub,
    device: &str,
    reported_hash: Option<&str>,
) -> Result<bool, DbError> {
    let peer = hub.get_peer(device).filter(|p| p.music_engine_ready);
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
    let reported = reported_hash.map(str::to_owned);
    let payload = main.write(move |tx| {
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
                let matched = tx.execute(
                    "UPDATE device_music_sync_state SET applied_bundle_hash=?1, sync_state='synced',
                       last_sync_detail='', updated_at=?2 WHERE device_id=?3 AND desired_bundle_hash=?1
                       AND sync_state NOT IN ('pending_offline','pushing','failed')",
                    params![bundle_hash, now_unix_ms(), dev],
                )?;
                if matched > 0 { return Ok(None); }
            }
        }
        let operation_id = new_id();
        let mut metadata = sources.clone();
        for item in &mut metadata { item.script.clear(); }
        let manifest = serde_json::to_string(&metadata).map_err(|_| rusqlite::Error::InvalidQuery)?;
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

pub(crate) async fn sync_tts(
    main: &SqliteStore,
    hub: &AgentHub,
    device: &str,
    reported: Option<&str>,
) -> Result<(), DbError> {
    if let Some(peer) = hub.get_peer(device).filter(|p| p.tts_ready) {
        let cfg = load_effective_tts_config(main, device).await?;
        if reported != Some(cfg.config_sha256.as_str())
            && peer
                .send_zero_seq(MessageType::TtsConfigSync, &cfg)
                .await
                .is_err()
        {
            tracing::warn!(device, "TTS configuration will be retried on reconnect");
        }
    }
    Ok(())
}
