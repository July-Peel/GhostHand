//! Chat message pagination, submission, clearing, and LLM session metrics (`device_llm_sessions`).

use gh_protocol::now_unix_ms;
use rusqlite::{params, OptionalExtension};
use serde::Serialize;
use thiserror::Error;

use crate::db::{DbError, SqliteStore};

#[derive(Debug, Error)]
pub enum ChatError {
    #[error("设备不存在。")]
    DeviceNotFound,
    #[error("消息长度须为 1–2000 个字符。")]
    InvalidMessage,
    #[error("数据库错误：{0}")]
    Db(#[from] DbError),
}

#[derive(Debug, Clone, Serialize)]
pub struct ChatMessageDto {
    pub id: i64,
    pub sender: String,
    #[serde(rename = "type")]
    pub msg_type: String,
    pub text: String,
    pub created_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LlmSessionMetricsDto {
    pub session_tokens: i64,
    pub cached_tokens: i64,
    pub cache_hit_rate: f64,
    pub compaction_count: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct MessagePageDto {
    pub messages: Vec<ChatMessageDto>,
    pub has_older: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub llm_session: Option<LlmSessionMetricsDto>,
}

pub async fn get_messages_page(
    main: &SqliteStore,
    device_id: &str,
    before: Option<i64>,
) -> Result<MessagePageDto, ChatError> {
    let dev = device_id.to_owned();
    let res = main
        .read(move |conn| {
            let exists: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM devices WHERE id = ?1)",
                    params![dev],
                    |r| r.get::<_, i64>(0),
                )?
                != 0;
            if !exists {
                return Ok(None);
            }

            let mut list = Vec::new();
            let limit = 41i64;
            if let Some(cursor) = before {
                let mut stmt = conn.prepare(
                    "SELECT id, sender, type, text, payload_json, created_at
                     FROM chat_messages
                     WHERE device_id = ?1 AND id < ?2
                     ORDER BY id DESC LIMIT ?3",
                )?;
                let rows = stmt.query_map(params![dev, cursor, limit], map_message_row)?;
                for row in rows {
                    list.push(row?);
                }
            } else {
                let mut stmt = conn.prepare(
                    "SELECT id, sender, type, text, payload_json, created_at
                     FROM chat_messages
                     WHERE device_id = ?1
                     ORDER BY id DESC LIMIT ?2",
                )?;
                let rows = stmt.query_map(params![dev, limit], map_message_row)?;
                for row in rows {
                    list.push(row?);
                }
            }

            let has_older = list.len() > 40;
            if has_older {
                list.truncate(40);
            }
            list.reverse();

            let llm_session: Option<LlmSessionMetricsDto> = conn
                .query_row(
                    "SELECT last_input_tokens, last_cached_tokens, total_input_tokens,
                            total_cached_tokens, compaction_count
                     FROM device_llm_sessions WHERE device_id = ?1",
                    params![dev],
                    |r| {
                        let last_in: i64 = r.get(0)?;
                        let last_cached: i64 = r.get(1)?;
                        let total_in: i64 = r.get(2)?;
                        let total_cached: i64 = r.get(3)?;
                        let compactions: i64 = r.get(4)?;
                        let rate = if total_in > 0 {
                            (total_cached as f64) / (total_in as f64)
                        } else {
                            0.0
                        };
                        Ok(LlmSessionMetricsDto {
                            session_tokens: last_in,
                            cached_tokens: last_cached,
                            cache_hit_rate: rate,
                            compaction_count: compactions,
                        })
                    },
                )
                .optional()?;

            Ok(Some(MessagePageDto {
                messages: list,
                has_older,
                llm_session,
            }))
        })
        .await?;

    res.ok_or(ChatError::DeviceNotFound)
}

fn map_message_row(r: &rusqlite::Row<'_>) -> Result<ChatMessageDto, rusqlite::Error> {
    let payload_str: Option<String> = r.get(4)?;
    Ok(ChatMessageDto {
        id: r.get(0)?,
        sender: r.get(1)?,
        msg_type: r.get(2)?,
        text: r.get(3)?,
        payload: payload_str.and_then(|s| serde_json::from_str(&s).ok()),
        created_at: r.get(5)?,
    })
}

pub async fn send_text_message(
    main: &SqliteStore,
    device_id: &str,
    raw_text: &str,
) -> Result<i64, ChatError> {
    send_chat_message_with_payload(main, device_id, raw_text, None).await
}

/// 发送文本或带图片附件负载的聊天消息，并写入浏览器变更事件。
pub async fn send_chat_message_with_payload(
    main: &SqliteStore,
    device_id: &str,
    raw_text: &str,
    payload: Option<serde_json::Value>,
) -> Result<i64, ChatError> {
    let text = raw_text.trim().to_owned();
    let chars = text.chars().count();
    let has_attachments = payload
        .as_ref()
        .and_then(|v| v.get("attachments"))
        .and_then(|v| v.as_array())
        .is_some_and(|arr| !arr.is_empty());
    if (!has_attachments && chars == 0) || chars > 2000 {
        return Err(ChatError::InvalidMessage);
    }
    let payload_json = payload.map(|v| v.to_string());
    let dev = device_id.to_owned();
    let now = now_unix_ms();

    let res = main
        .write_result(move |tx| -> Result<i64, ChatError> {
            let exists: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM devices WHERE id = ?1)",
                    params![dev],
                    |r| r.get::<_, i64>(0),
                )
                .map_err(DbError::Sqlite)?
                != 0;
            if !exists {
                return Err(ChatError::DeviceNotFound);
            }
            tx.execute(
                "INSERT INTO chat_messages(device_id, sender, type, text, payload_json, created_at)
                 VALUES (?1, 'user', 'text', ?2, ?3, ?4)",
                params![dev, text, payload_json, now],
            )
            .map_err(DbError::Sqlite)?;
            let id = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO browser_events(device_id) VALUES (?1)",
                params![dev],
            )
            .map_err(DbError::Sqlite)?;
            Ok(id)
        })
        .await?;
    res
}

pub async fn clear_device_messages(
    main: &SqliteStore,
    device_id: &str,
    user_id: i64,
) -> Result<(), ChatError> {
    let dev = device_id.to_owned();
    let now = now_unix_ms();
    main.write(move |tx| {
        tx.execute("DELETE FROM chat_messages WHERE device_id = ?1", params![dev])?;
        tx.execute("DELETE FROM device_llm_sessions WHERE device_id = ?1", params![dev])?;
        tx.execute(
            "INSERT INTO audit_logs(user_id, device_id, action, created_at)
             VALUES (?1, ?2, 'chat.clear', ?3)",
            params![user_id, dev, now],
        )?;
        Ok(())
    })
    .await?;
    Ok(())
}
