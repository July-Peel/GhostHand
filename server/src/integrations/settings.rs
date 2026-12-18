//! Encrypted `integration_settings` store (WebDAV + LLM) compatible with Go `settings.Service`.

use gh_protocol::now_unix_ms;
use rusqlite::params;
use serde::{Deserialize, Serialize};

use crate::auth::SettingsCipher;
use crate::db::{DbError, SqliteStore};

pub const DEFAULT_COMPACT_THRESHOLD: i64 = 60_000;
pub const DEFAULT_LLM_INSTRUCTIONS: &str = "你是 GhostHand 设备控制助手。请先观察设备状态再执行最小必要步骤，高风险操作必须向管理员确认。";

#[derive(Debug, Clone, Serialize)]
pub struct WebDavSettingsDto {
    pub url: String,
    pub username: String,
    pub password: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct LlmSettingsDto {
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    pub instructions: String,
    pub default_instructions: String,
    pub compact_threshold: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SystemSettingsDto {
    pub webdav: WebDavSettingsDto,
    pub llm: LlmSettingsDto,
}

#[derive(Debug, Clone, Serialize)]
pub struct FreeChatStatusDto {
    pub enabled: bool,
    pub model: String,
    pub task_state: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SaveWebDavInput {
    pub url: String,
    pub username: String,
    pub password: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SaveLlmInput {
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    #[serde(default)]
    pub instructions: String,
    pub compact_threshold: i64,
}

pub async fn read_system_settings(
    main: &SqliteStore,
    cipher: &SettingsCipher,
) -> Result<SystemSettingsDto, DbError> {
    let rows: Vec<(String, String, String, Option<Vec<u8>>, String, i64)> = main
        .read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT kind, endpoint, label, secret, COALESCE(instructions, ''), COALESCE(compact_threshold, 60000)
                 FROM integration_settings",
            )?;
            let mapped = stmt.query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            })?;
            let mut list = Vec::new();
            for row in mapped {
                list.push(row?);
            }
            Ok(list)
        })
        .await?;

    let mut webdav = WebDavSettingsDto {
        url: String::new(),
        username: String::new(),
        password: String::new(),
    };
    let mut llm = LlmSettingsDto {
        base_url: String::new(),
        model: String::new(),
        api_key: String::new(),
        instructions: DEFAULT_LLM_INSTRUCTIONS.to_owned(),
        default_instructions: DEFAULT_LLM_INSTRUCTIONS.to_owned(),
        compact_threshold: DEFAULT_COMPACT_THRESHOLD,
    };

    for (kind, endpoint, label, secret, instructions, compact_threshold) in rows {
        let plain_secret = secret
            .and_then(|bytes| cipher.open(kind.as_bytes(), &bytes).ok())
            .and_then(|b| String::from_utf8(b).ok())
            .unwrap_or_default();
        if kind == "webdav" {
            webdav = WebDavSettingsDto {
                url: endpoint,
                username: label,
                password: plain_secret,
            };
        } else if kind == "llm" {
            llm = LlmSettingsDto {
                base_url: endpoint,
                model: label,
                api_key: plain_secret,
                instructions: if instructions.trim().is_empty() {
                    DEFAULT_LLM_INSTRUCTIONS.to_owned()
                } else {
                    instructions
                },
                default_instructions: DEFAULT_LLM_INSTRUCTIONS.to_owned(),
                compact_threshold,
            };
        }
    }

    Ok(SystemSettingsDto { webdav, llm })
}

pub async fn free_chat_status(
    main: &SqliteStore,
    cipher: &SettingsCipher,
) -> Result<FreeChatStatusDto, DbError> {
    let settings = read_system_settings(main, cipher).await?;
    let enabled = !settings.llm.base_url.is_empty()
        && !settings.llm.model.is_empty()
        && !settings.llm.api_key.trim().is_empty();
    Ok(FreeChatStatusDto {
        enabled,
        model: settings.llm.model,
        task_state: "idle".to_owned(),
    })
}

pub async fn save_webdav_settings(
    main: &SqliteStore,
    cipher: &SettingsCipher,
    input: SaveWebDavInput,
) -> Result<(), String> {
    let endpoint = input.url.trim().to_owned();
    let now = now_unix_ms();
    if endpoint.is_empty() {
        main.write(|tx| {
            tx.execute("DELETE FROM integration_settings WHERE kind = 'webdav'", [])?;
            Ok(())
        })
        .await
        .map_err(|e| e.to_string())?;
        return Ok(());
    }
    let sealed = if input.password.is_empty() {
        None
    } else {
        Some(
            cipher
                .seal(b"webdav", input.password.as_bytes())
                .map_err(|e| e.to_string())?,
        )
    };
    let username = input.username.trim().to_owned();
    main.write(move |tx| {
        tx.execute(
            "INSERT INTO integration_settings(kind, endpoint, label, secret, updated_at)
             VALUES ('webdav', ?1, ?2, ?3, ?4)
             ON CONFLICT(kind) DO UPDATE SET
                endpoint = excluded.endpoint,
                label = excluded.label,
                secret = excluded.secret,
                updated_at = excluded.updated_at",
            params![endpoint, username, sealed, now],
        )?;
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())
}

pub async fn save_llm_settings(
    main: &SqliteStore,
    cipher: &SettingsCipher,
    input: SaveLlmInput,
) -> Result<(), String> {
    if input.compact_threshold != 0 && !(20_000..=200_000).contains(&input.compact_threshold) {
        return Err("自动压缩阈值须为 20000 至 200000 Tokens，填 0 可关闭。".into());
    }
    let endpoint = input.base_url.trim().to_owned();
    let now = now_unix_ms();
    if endpoint.is_empty() {
        main.write(|tx| {
            tx.execute("DELETE FROM integration_settings WHERE kind = 'llm'", [])?;
            Ok(())
        })
        .await
        .map_err(|e| e.to_string())?;
        return Ok(());
    }
    let sealed = if input.api_key.is_empty() {
        None
    } else {
        Some(
            cipher
                .seal(b"llm", input.api_key.as_bytes())
                .map_err(|e| e.to_string())?,
        )
    };
    let model = input.model.trim().to_owned();
    let instructions = input.instructions.trim().to_owned();
    main.write(move |tx| {
        tx.execute(
            "INSERT INTO integration_settings(kind, endpoint, label, secret, instructions, compact_threshold, updated_at)
             VALUES ('llm', ?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(kind) DO UPDATE SET
                endpoint = excluded.endpoint,
                label = excluded.label,
                secret = excluded.secret,
                instructions = excluded.instructions,
                compact_threshold = excluded.compact_threshold,
                updated_at = excluded.updated_at",
            params![endpoint, model, sealed, instructions, input.compact_threshold, now],
        )?;
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())
}
