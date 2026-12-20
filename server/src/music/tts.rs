//! TTS configuration persistence (`tts_configs` & `device_tts_sync_state`) preserving exact
//! `TtsConfigSyncPayload::compute_hash()` digest parity with Go.

use gh_protocol::{now_unix_ms, TtsConfigSyncPayload};
pub use gh_tts::default_tts_config;
use gh_tts::validate_config;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Map, Value};

use crate::db::{DbError, SqliteStore};

fn overrides(conn: &Connection, scope: &str) -> rusqlite::Result<Map<String, Value>> {
    let row = conn
        .query_row(
            "SELECT overrides_json, provider, voice, rate, pitch, volume_pct, music_policy,
                marquee_mode, edge_endpoint, edge_client_token, edge_chromium_ver,
                edge_sec_gec_ver, proxy_url FROM tts_configs WHERE scope=?1",
            [scope],
            |r| {
                let raw: String = r.get(0)?;
                let mut fields: Map<String, Value> =
                    serde_json::from_str(&raw).map_err(|_| rusqlite::Error::InvalidQuery)?;
                // Earlier Rust builds populated columns only, while Go stored partial overrides.
                if fields.is_empty() {
                    for col in 1..13 {
                        let key = r.as_ref().column_name(col)?;
                        let value = if key == "volume_pct" {
                            json!(r.get::<_, i32>(col)?)
                        } else {
                            json!(r.get::<_, String>(col)?)
                        };
                        fields.insert(key.to_owned(), value);
                    }
                }
                fields.retain(|k, v| {
                    !v.is_null()
                        && !matches!(
                            k.as_str(),
                            "config_sha256" | "inherit_global" | "push_online_devices"
                        )
                });
                Ok(fields)
            },
        )
        .optional()?;
    Ok(row.unwrap_or_default())
}

fn overlay(
    cfg: TtsConfigSyncPayload,
    fields: Map<String, Value>,
) -> rusqlite::Result<TtsConfigSyncPayload> {
    let mut value = json!(cfg);
    value.as_object_mut().unwrap().extend(fields);
    let mut result: TtsConfigSyncPayload =
        serde_json::from_value(value).map_err(|_| rusqlite::Error::InvalidQuery)?;
    result.config_sha256 = result.compute_hash();
    Ok(result)
}

pub(crate) fn effective_in_db(
    conn: &Connection,
    device: &str,
) -> rusqlite::Result<TtsConfigSyncPayload> {
    let global = overlay(default_tts_config(), overrides(conn, "global")?)?;
    if device.is_empty() {
        return Ok(global);
    }
    overlay(global, overrides(conn, &format!("device:{device}"))?)
}

pub async fn load_effective_tts_config(
    main: &SqliteStore,
    device: &str,
) -> Result<TtsConfigSyncPayload, DbError> {
    let dev = device.to_owned();
    main.read(move |conn| effective_in_db(conn, &dev)).await
}

pub async fn load_global_tts_config(main: &SqliteStore) -> Result<TtsConfigSyncPayload, DbError> {
    load_effective_tts_config(main, "").await
}

pub async fn tts_devices(main: &SqliteStore) -> Result<Vec<Value>, DbError> {
    main.read(|conn| {
        let mut stmt = conn.prepare(
            "SELECT d.id,d.name,t.scope IS NULL,s.config_sha256,s.error,s.synced_at
             FROM devices d LEFT JOIN tts_configs t ON t.scope='device:'||d.id
             LEFT JOIN device_tts_sync_state s ON s.device_id=d.id
             WHERE d.is_demo=0 AND d.platform IN ('windows','android') ORDER BY d.name,d.id",
        )?;
        let rows = stmt.query_map([], |r| {
            let id: String = r.get(0)?;
            let cfg = effective_in_db(conn, &id)?;
            let error = r.get::<_, Option<String>>(4)?.unwrap_or_default();
            let synced = error.is_empty() && r.get::<_, Option<String>>(3)?.as_ref() == Some(&cfg.config_sha256);
            Ok(json!({
                "device_id": id, "device_name": r.get::<_,String>(1)?,
                "inherit_global": r.get::<_,bool>(2)?, "config": cfg,
                "synced": synced, "error": error, "synced_at": r.get::<_,Option<i64>>(5)?.unwrap_or(0),
            }))
        })?;
        rows.collect()
    }).await
}

pub async fn save_tts_config(
    main: &SqliteStore,
    device: &str,
    input: Value,
    user_id: i64,
) -> Result<TtsConfigSyncPayload, String> {
    let device = device.to_owned();
    let mut patch = input.as_object().cloned().ok_or("语音配置需要 JSON 对象")?;
    let inherit = patch.remove("inherit_global").is_some_and(|v| v == true);
    patch.remove("config_sha256");
    patch.remove("push_online_devices");
    patch.retain(|_, v| !v.is_null());
    let keys = json!(default_tts_config());
    if patch
        .keys()
        .any(|k| k != "proxy_url" && keys.get(k).is_none())
    {
        return Err("语音配置包含未知字段".into());
    }
    let now = now_unix_ms();
    main.write_result(move |tx| -> Result<_, String> {
        let db_err = |e: rusqlite::Error| e.to_string();
        let scope_owned = if device.is_empty() { "global".to_owned() } else { format!("device:{device}") };
        if !device.is_empty() {
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM devices WHERE id=?1 AND is_demo=0 AND platform IN ('windows','android'))",
                [&device], |r| r.get(0),
            ).map_err(db_err)?;
            if !exists { return Err("设备不存在或不支持语音配置".into()); }
            if inherit {
                tx.execute("DELETE FROM tts_configs WHERE scope=?1", [&scope_owned]).map_err(db_err)?;
                return effective_in_db(tx, "").map_err(db_err);
            }
        }
        if patch.is_empty() { return effective_in_db(tx, &device).map_err(db_err); }
        let mut fields = overrides(tx, &scope_owned).map_err(db_err)?;
        fields.extend(patch);
        let raw = Value::Object(fields.clone()).to_string();
        let base = if device.is_empty() { default_tts_config() } else { effective_in_db(tx, "").map_err(db_err)? };
        let cfg = overlay(base, fields).map_err(|_| "语音配置字段类型错误".to_owned())?;
        validate_config(&cfg)?;
        tx.execute(
            "INSERT INTO tts_configs(
                scope, config_sha256, provider, voice, rate, pitch, volume_pct,
                music_policy, marquee_mode, edge_endpoint, edge_client_token,
                edge_chromium_ver, edge_sec_gec_ver, proxy_url, updated_at, overrides_json, updated_by
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)
             ON CONFLICT(scope) DO UPDATE SET
                config_sha256 = excluded.config_sha256,
                provider = excluded.provider,
                voice = excluded.voice,
                rate = excluded.rate,
                pitch = excluded.pitch,
                volume_pct = excluded.volume_pct,
                music_policy = excluded.music_policy,
                marquee_mode = excluded.marquee_mode,
                edge_endpoint = excluded.edge_endpoint,
                edge_client_token = excluded.edge_client_token,
                edge_chromium_ver = excluded.edge_chromium_ver,
                edge_sec_gec_ver = excluded.edge_sec_gec_ver,
                proxy_url = excluded.proxy_url,
                overrides_json = excluded.overrides_json,
                updated_by = excluded.updated_by,
                updated_at = excluded.updated_at",
            params![
                scope_owned,
                cfg.config_sha256,
                cfg.provider,
                cfg.voice,
                cfg.rate,
                cfg.pitch,
                cfg.volume_pct,
                cfg.music_policy,
                cfg.marquee_mode,
                cfg.edge_endpoint,
                cfg.edge_client_token,
                cfg.edge_chromium_ver,
                cfg.edge_sec_gec_ver,
                cfg.proxy_url,
                now, raw, user_id,
            ],
        ).map_err(db_err)?;
        Ok(cfg)
    }).await.map_err(|e| e.to_string())?
}
