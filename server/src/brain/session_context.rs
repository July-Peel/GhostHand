//! 多轮 LLM 会话上下文补充逻辑：快捷结果游标注入、紧邻上一张图片读取与换模型纯文本迁移（对齐 Go `llm_session.go`）。

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use gh_protocol::now_unix_ms;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

use crate::brain::session_context_models::{PreviousVisualAttachment, QuickCommandNotesResult};
use crate::db::SqliteStore;
use crate::http::session::AppState;

/// 单条快捷状态卡注入提示词的最大字符数（按 UTF-8 字符计数，与 Go `limitText(payload, 800)` 一致）。
pub const QUICK_NOTE_MAX_CHARS: usize = 800;

/// 紧邻上一张图片回溯的最大时间窗口（10 分钟，与 Go `previousVisualAttachment` 一致）。
pub const PREV_VISUAL_WINDOW_MS: i64 = 10 * 60 * 1000;

/// 按 UTF-8 字符边界安全截断文本，避免在多字节中文字符中间切片导致 panic。
pub fn limit_utf8_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let taken: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{taken}…")
    } else {
        taken
    }
}

/// 查询当前设备在 `after_id` 之后最近 10 张快捷指令结果卡（`status_card` / `media`），逆序取数后还原正序。
pub async fn load_quick_command_notes(
    main: &SqliteStore,
    device_id: &str,
    after_id: i64,
) -> QuickCommandNotesResult {
    if device_id == crate::agents::inventory::FREE_CHAT_DEVICE_ID {
        return QuickCommandNotesResult {
            notes: Vec::new(),
            latest_message_id: after_id,
        };
    }
    let dev = device_id.to_owned();
    let rows = main
        .read(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT m.id, m.type, COALESCE(m.payload_json, '{}'), t.capability
                 FROM chat_messages m
                 JOIN tasks t ON t.id = m.task_id
                 WHERE m.device_id = ?1
                   AND m.id > ?2
                   AND t.source = 'quick'
                   AND m.type IN ('status_card', 'media')
                 ORDER BY m.id DESC
                 LIMIT 10",
            )?;
            let mapped = stmt.query_map(params![dev, after_id], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?;
            let mut out = Vec::new();
            for item in mapped {
                out.push(item?);
            }
            Ok(out)
        })
        .await
        .unwrap_or_default();

    if rows.is_empty() {
        return QuickCommandNotesResult {
            notes: Vec::new(),
            latest_message_id: after_id,
        };
    }

    let mut latest = after_id;
    let mut notes = Vec::with_capacity(rows.len());
    for (id, msg_type, payload, capability) in rows.into_iter().rev() {
        latest = latest.max(id);
        let slash = match capability.as_str() {
            "device.battery" => "/battery",
            "device.info" => "/info",
            "screen.capture" => "/screenshot",
            other => other,
        };
        if msg_type == "media" {
            let att_id = serde_json::from_str::<Value>(&payload)
                .ok()
                .and_then(|v| v.get("id").and_then(|s| s.as_str()).map(str::to_owned))
                .unwrap_or_default();
            if !att_id.is_empty() {
                notes.push(format!(
                    "[期间用户执行了快捷指令 {slash}，截图附件 ID: {att_id}]"
                ));
            }
        } else {
            let summary = limit_utf8_chars(&payload, QUICK_NOTE_MAX_CHARS);
            notes.push(format!(
                "[期间用户执行了快捷指令 {slash}，状态快照: {summary}]"
            ));
        }
    }

    QuickCommandNotesResult {
        notes,
        latest_message_id: latest,
    }
}

/// 当本轮为纯文字消息时，按 Go 规则仅检查同设备 10 分钟内紧邻的上一条用户消息（仅图片或 `/screenshot`）并读取授权附件。
pub async fn load_previous_visual_attachment(
    state: &AppState,
    device_id: &str,
    current_task_id: &str,
) -> Option<PreviousVisualAttachment> {
    let dev = device_id.to_owned();
    let cur_tid = current_task_id.to_owned();
    let now = now_unix_ms();

    let prev_att_id: Option<String> = state
        .stores
        .main
        .read(move |conn| {
            let cur_msg_id: Option<i64> = conn
                .query_row(
                    "SELECT id FROM chat_messages
                     WHERE device_id = ?1 AND task_id = ?2 AND sender = 'user' AND type = 'text'
                     ORDER BY id DESC LIMIT 1",
                    params![dev, cur_tid],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(before_id) = cur_msg_id else {
                return Ok(None);
            };
            let prev: Option<(String, Option<String>, i64)> = conn
                .query_row(
                    "SELECT text, task_id, created_at FROM chat_messages
                     WHERE device_id = ?1 AND id < ?2 AND sender = 'user' AND type = 'text'
                     ORDER BY id DESC LIMIT 1",
                    params![dev, before_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some((prev_text, prev_task_id, prev_created_at)) = prev else {
                return Ok(None);
            };
            if !(0..=PREV_VISUAL_WINDOW_MS).contains(&now.saturating_sub(prev_created_at)) {
                return Ok(None);
            }
            let trimmed = prev_text.trim();
            if trimmed.is_empty() {
                if let Some(tid) = prev_task_id {
                    return conn
                        .query_row(
                            "SELECT a.id FROM attachments a JOIN tasks t ON t.id=a.task_id
                             WHERE a.task_id=?1 AND t.device_id=?2 AND a.upload_id GLOB 'user_*'
                             ORDER BY a.upload_id DESC LIMIT 1",
                            params![tid, dev],
                            |r| r.get(0),
                        )
                        .optional();
                }
                return Ok(None);
            }
            if trimmed.eq_ignore_ascii_case("/screenshot")
                || trimmed.eq_ignore_ascii_case("/screen")
                || trimmed == "截图"
            {
                let tid = prev_task_id.unwrap_or_default();
                return conn
                    .query_row(
                        "SELECT a.id
                         FROM chat_messages m
                         JOIN tasks t ON t.id = m.task_id AND t.device_id=m.device_id
                         JOIN attachments a ON a.task_id=t.id AND a.id=CASE WHEN json_valid(m.payload_json)
                            THEN json_extract(m.payload_json, '$.id') END
                         WHERE m.device_id = ?1
                           AND t.source = 'quick'
                           AND t.capability = 'screen.capture'
                           AND m.type = 'media'
                           AND json_valid(m.payload_json)
                           AND (t.id = ?2 OR (?2 = '' AND t.created_at = ?3))
                         ORDER BY m.id DESC LIMIT 1",
                        params![dev, tid, prev_created_at],
                        |r| r.get::<_, Option<String>>(0),
                    )
                    .optional()
                    .map(|opt| opt.flatten());
            }
            Ok(None)
        })
        .await
        .ok()
        .flatten();

    let att_id = prev_att_id?;
    let bytes = crate::workbench::attachments::read(state, &att_id, false)
        .await
        .ok()??;
    let url = format!("data:image/jpeg;base64,{}", STANDARD.encode(bytes));
    Some(PreviousVisualAttachment {
        image_parts: vec![json!({ "type": "input_image", "image_url": url })],
        note: "\n\n[附图来自紧邻上一条消息。]".to_owned(),
    })
}

/// 当模型、服务地址或系统指令变化时，读取最近 20 条可迁移的纯文本聊天记录保留基本上下文（对齐 Go `previousChatText`）。
pub async fn load_previous_chat_text(
    main: &SqliteStore,
    device_id: &str,
    task_id: &str,
) -> Result<Vec<Value>, crate::db::DbError> {
    let dev = device_id.to_owned();
    let tid = task_id.to_owned();
    let rows = main
        .read(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT m.sender, substr(m.text, 1, 2000)
                 FROM chat_messages m LEFT JOIN tasks t ON t.id=m.task_id AND t.device_id=m.device_id
                 WHERE m.device_id=?1 AND m.type='text' AND m.sender IN ('user','agent') AND trim(m.text)<>''
                   AND m.id < (SELECT MIN(id) FROM chat_messages WHERE device_id=?1 AND task_id=?2 AND sender='user')
                   AND (m.task_id IS NULL OR (t.source IN ('brain','chat') AND t.state='succeeded'))
                 ORDER BY m.id DESC LIMIT 20",
            )?;
            let mapped = stmt.query_map(params![dev, tid], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            let mut out = Vec::new();
            for item in mapped {
                out.push(item?);
            }
            Ok(out)
        })
        .await?;

    Ok(rows
        .into_iter()
        .rev()
        .map(|(sender, text)| {
            let role = if sender == "user" {
                "user"
            } else {
                "assistant"
            };
            json!({ "role": role, "content": text })
        })
        .collect())
}
