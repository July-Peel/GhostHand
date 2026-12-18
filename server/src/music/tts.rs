//! TTS configuration persistence (`tts_configs` & `device_tts_sync_state`) preserving exact
//! `TtsConfigSyncPayload::compute_hash()` digest parity with Go.

use gh_protocol::{now_unix_ms, TtsConfigSyncPayload};
use gh_tts::validate_tts_config;
use rusqlite::{params, OptionalExtension};
use serde::Serialize;

use crate::db::{DbError, SqliteStore};

#[derive(Debug, Clone, Serialize)]
pub struct TtsVoiceDto {
    pub id: String,
    pub short_name: String,
    pub locale: String,
}

pub fn default_tts_config() -> TtsConfigSyncPayload {
    let mut cfg = TtsConfigSyncPayload {
        config_sha256: String::new(),
        provider: "edge_tts".into(),
        voice: "zh-CN-XiaoxiaoNeural".into(),
        rate: "+0%".into(),
        pitch: "+0Hz".into(),
        volume_pct: 85,
        music_policy: "duck".into(),
        marquee_mode: "flash_then_banner".into(),
        edge_endpoint: "wss://speech.platform.bing.com/consumer/speech/synthesize/readaloud/edge/v1".into(),
        edge_client_token: "6A5AA1D4EAFF4E9FB37E23D68491D6F4".into(),
        edge_chromium_ver: "130.0.2849.68".into(),
        edge_sec_gec_ver: "1-130.0.2849.68".into(),
        proxy_url: String::new(),
    };
    cfg.config_sha256 = cfg.compute_hash();
    cfg
}

pub fn builtin_zh_voices() -> Vec<TtsVoiceDto> {
    vec![
        TtsVoiceDto { id: "zh-CN-XiaoxiaoNeural".into(), short_name: "晓晓 (女声)".into(), locale: "zh-CN".into() },
        TtsVoiceDto { id: "zh-CN-YunjianNeural".into(), short_name: "云健 (男声)".into(), locale: "zh-CN".into() },
        TtsVoiceDto { id: "zh-CN-YunxiNeural".into(), short_name: "云希 (男声)".into(), locale: "zh-CN".into() },
        TtsVoiceDto { id: "zh-CN-XiaoyiNeural".into(), short_name: "晓伊 (女声)".into(), locale: "zh-CN".into() },
    ]
}

/// 读取指定设备生效的 TTS 配置（优先设备独立覆盖 `device:<id>`，否则回退 `global` 与默认值）。
pub async fn load_effective_tts_config(
    main: &SqliteStore,
    device_id: &str,
) -> Result<TtsConfigSyncPayload, DbError> {
    let scope = format!("device:{device_id}");
    let device_cfg: Option<TtsConfigSyncPayload> = main
        .read(move |conn| {
            conn.query_row(
                "SELECT config_sha256, provider, voice, rate, pitch, volume_pct,
                        music_policy, marquee_mode, edge_endpoint, edge_client_token,
                        edge_chromium_ver, edge_sec_gec_ver, COALESCE(proxy_url, '')
                 FROM tts_configs WHERE scope = ?1",
                params![scope],
                |r| {
                    Ok(TtsConfigSyncPayload {
                        config_sha256: r.get(0)?,
                        provider: r.get(1)?,
                        voice: r.get(2)?,
                        rate: r.get(3)?,
                        pitch: r.get(4)?,
                        volume_pct: r.get(5)?,
                        music_policy: r.get(6)?,
                        marquee_mode: r.get(7)?,
                        edge_endpoint: r.get(8)?,
                        edge_client_token: r.get(9)?,
                        edge_chromium_ver: r.get(10)?,
                        edge_sec_gec_ver: r.get(11)?,
                        proxy_url: r.get(12)?,
                    })
                },
            )
            .optional()
        })
        .await?;
    if let Some(cfg) = device_cfg {
        return Ok(cfg);
    }
    load_global_tts_config(main).await
}

pub async fn load_global_tts_config(main: &SqliteStore) -> Result<TtsConfigSyncPayload, DbError> {
    let row: Option<TtsConfigSyncPayload> = main
        .read(|conn| {
            conn.query_row(
                "SELECT config_sha256, provider, voice, rate, pitch, volume_pct,
                        music_policy, marquee_mode, edge_endpoint, edge_client_token,
                        edge_chromium_ver, edge_sec_gec_ver, COALESCE(proxy_url, '')
                 FROM tts_configs WHERE scope = 'global'",
                [],
                |r| {
                    Ok(TtsConfigSyncPayload {
                        config_sha256: r.get(0)?,
                        provider: r.get(1)?,
                        voice: r.get(2)?,
                        rate: r.get(3)?,
                        pitch: r.get(4)?,
                        volume_pct: r.get(5)?,
                        music_policy: r.get(6)?,
                        marquee_mode: r.get(7)?,
                        edge_endpoint: r.get(8)?,
                        edge_client_token: r.get(9)?,
                        edge_chromium_ver: r.get(10)?,
                        edge_sec_gec_ver: r.get(11)?,
                        proxy_url: r.get(12)?,
                    })
                },
            )
            .optional()
        })
        .await?;
    Ok(row.unwrap_or_else(default_tts_config))
}

pub async fn save_tts_config(
    main: &SqliteStore,
    scope: &str,
    mut cfg: TtsConfigSyncPayload,
) -> Result<TtsConfigSyncPayload, String> {
    validate_tts_config(&cfg).map_err(|e| e.to_string())?;
    cfg.config_sha256 = cfg.compute_hash();
    let saved = cfg.clone();
    let scope_owned = scope.to_owned();
    let now = now_unix_ms();

    main.write(move |tx| {
        tx.execute(
            "INSERT INTO tts_configs(
                scope, config_sha256, provider, voice, rate, pitch, volume_pct,
                music_policy, marquee_mode, edge_endpoint, edge_client_token,
                edge_chromium_ver, edge_sec_gec_ver, proxy_url, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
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
                now
            ],
        )?;
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?;

    Ok(saved)
}
