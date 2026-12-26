//! Chat message pagination, submission, clearing, and LLM session metrics (`device_llm_sessions`).

use gh_protocol::{now_unix_ms, Lane, MessageType, TaskAssignment, BRAIN_TASK_CAPABILITY};
use rusqlite::{params, OptionalExtension};
use serde::Serialize;
use serde_json::{json, Value};
use thiserror::Error;

use crate::agents::outbox::enqueue_outbox_in_tx;
use crate::auth::SettingsCipher;
use crate::db::{DbError, SqliteStore};
use crate::integrations::read_system_settings;
use crate::workbench::models::{QuickCommandSpec, SubmittedChatOutcome};
use crate::workbench::reports::{append_task_event_in_tx, new_task_id};

const QUICK_COMMANDS: &[QuickCommandSpec] = &[
    QuickCommandSpec {
        slash: "/info",
        title: "设备状态",
        capability: "device.info",
        lane: Lane::Bg,
    },
    QuickCommandSpec {
        slash: "/battery",
        title: "电池状态",
        capability: "device.battery",
        lane: Lane::Bg,
    },
    QuickCommandSpec {
        slash: "/screen",
        title: "截取屏幕",
        capability: "screen.capture",
        lane: Lane::Ui,
    },
];

#[derive(Debug, Error)]
pub enum ChatError {
    #[error("设备不存在。")]
    DeviceNotFound,
    #[error("消息长度须为 1–2000 个字符。")]
    InvalidMessage,
    #[error("未配置模型，随意闲聊暂不可用。")]
    Disabled,
    #[error("原任务已清除或不允许重试。")]
    InvalidRetry,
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
            let exists: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM devices WHERE id = ?1)",
                params![dev],
                |r| r.get::<_, i64>(0),
            )? != 0;
            if !exists {
                return Ok(None);
            }

            let mut list = Vec::new();
            let limit = 41i64;
            if let Some(cursor) = before {
                let mut stmt = conn.prepare(
                    "SELECT id, sender, type, text, task_id, payload_json, created_at
                     FROM chat_messages
                     WHERE device_id = ?1 AND id < ?2
                     ORDER BY id DESC LIMIT ?3",
                )?;
                let rows = stmt.query_map(params![dev, cursor, limit], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, Option<String>>(5)?,
                        r.get::<_, i64>(6)?,
                    ))
                })?;
                for row in rows {
                    let (id, sender, msg_type, text, task_id, payload_str, created_at) = row?;
                    list.push(hydrate_message_dto(
                        conn,
                        id,
                        sender,
                        msg_type,
                        text,
                        task_id,
                        payload_str,
                        created_at,
                    )?);
                }
            } else {
                let mut stmt = conn.prepare(
                    "SELECT id, sender, type, text, task_id, payload_json, created_at
                     FROM chat_messages
                     WHERE device_id = ?1
                     ORDER BY id DESC LIMIT ?2",
                )?;
                let rows = stmt.query_map(params![dev, limit], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, Option<String>>(5)?,
                        r.get::<_, i64>(6)?,
                    ))
                })?;
                for row in rows {
                    let (id, sender, msg_type, text, task_id, payload_str, created_at) = row?;
                    list.push(hydrate_message_dto(
                        conn,
                        id,
                        sender,
                        msg_type,
                        text,
                        task_id,
                        payload_str,
                        created_at,
                    )?);
                }
            }

            let has_older = list.len() > 40;
            if has_older {
                list.truncate(40);
            }
            list.reverse();
            // External MCP confirmations are transient. Keep pagination and chat history untouched.
            if before.is_none() {
                let mut stmt=conn.prepare("SELECT c.rowid,c.id,c.task_id,c.summary,c.created_at,t.capability
                    FROM confirmations c JOIN tasks t ON t.id=c.task_id
                    WHERE t.source='mcp_approval' AND t.device_id=?1 AND t.state='waiting_user'
                    AND t.expires_at>?2 AND c.decision='pending' ORDER BY c.created_at")?;
                let rows=stmt.query_map(params![dev,now_unix_ms()],|row|{
                    let name=row.get::<_,String>(5)?;
                    Ok(ChatMessageDto{id:-row.get::<_,i64>(0)?,sender:"agent".into(),msg_type:"confirm_card".into(),
                        text:String::new(),created_at:row.get(4)?,payload:Some(json!({
                            "id":row.get::<_,String>(1)?,"task_id":row.get::<_,String>(2)?,
                            "summary":row.get::<_,String>(3)?,"decision":"pending","device_name":"外部 MCP","manual_only":true,
                            "target_device_id":dev,"risk_action":name,"risk_level":crate::brain::chat_plan::controller_risk(&name)
                        }))})
                })?;
                for row in rows {list.push(row?);}
            }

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

/// 按消息类型动态水合 `task_card`（实时状态与时间线）和 `confirm_card`（最新审批决策）载荷。
#[allow(clippy::too_many_arguments)]
fn hydrate_message_dto(
    conn: &rusqlite::Connection,
    id: i64,
    sender: String,
    msg_type: String,
    text: String,
    task_id: Option<String>,
    payload_str: Option<String>,
    created_at: i64,
) -> Result<ChatMessageDto, rusqlite::Error> {
    let mut payload = payload_str.and_then(|s| serde_json::from_str::<Value>(&s).ok());

    if msg_type == "task_card" {
        if let Some(ref tid) = task_id {
            if let Some(card) = load_task_card_json(conn, tid)? {
                payload = Some(card);
            }
        }
    } else if msg_type == "confirm_card" {
        if let Some(ref mut val) = payload {
            if let Some(cid) = val.get("id").and_then(|v| v.as_str()).map(str::to_owned) {
                let record = conn.query_row(
                    "SELECT CASE WHEN c.decision='pending' AND (c.created_at<=?3-300000
                               OR t.expires_at<=?3 OR t.state NOT IN ('waiting_user','paused'))
                           THEN 'cancelled' ELSE c.decision END, t.device_id,
                           COALESCE(NULLIF(c.target_device_id,''), t.device_id), d.name
                     FROM confirmations c JOIN tasks t ON t.id=c.task_id
                     LEFT JOIN devices d ON d.id=COALESCE(NULLIF(c.target_device_id,''), t.device_id)
                     WHERE c.id=?1 AND c.task_id=?2",
                    params![cid, task_id, now_unix_ms()],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?, r.get::<_, Option<String>>(3)?)),
                ).optional()?;
                if let Some(obj) = val.as_object_mut() {
                    obj.remove("device_name");
                    obj.remove("target_device_id");
                    if let Some((decision, owner, target, name)) = record {
                        obj.insert("decision".into(), json!(decision));
                        if target != owner {
                            obj.insert("device_name".into(), json!(name.as_deref().unwrap_or("设备已删除")));
                        }
                        obj.insert("target_device_id".into(), json!(target));
                    } else {
                        obj.insert("decision".into(), json!("cancelled"));
                    }
                }
            }
        }
    }

    Ok(ChatMessageDto {
        id,
        sender,
        msg_type,
        text,
        created_at,
        payload,
    })
}

/// 从 `tasks` 与 `task_events` 实时构造与 Web 端 `TaskCard` 契约一致的 JSON 卡片。
fn load_task_card_json(
    conn: &rusqlite::Connection,
    task_id: &str,
) -> Result<Option<Value>, rusqlite::Error> {
    let row: Option<(
        String,
        String,
        String,
        i32,
        i32,
        String,
        Option<i64>,
        Option<i64>,
        i64,
        String,
        i64,
        String,
        String,
        Option<i64>,
        i64,
    )> = conn
        .query_row(
            "SELECT source, title, state, step_index, step_total, step_name,
                    started_at, finished_at, expires_at, lane, elapsed_ms,
                    error_code, control, cancel_at, stalled
             FROM tasks WHERE id = ?1",
            params![task_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                    r.get(10)?,
                    r.get(11)?,
                    r.get(12)?,
                    r.get(13)?,
                    r.get(14)?,
                ))
            },
        )
        .optional()?;
    let Some((
        source,
        title,
        state,
        step_index,
        step_total,
        step_name,
        started_at,
        finished_at,
        expires_at,
        lane,
        elapsed_ms,
        error_code,
        control,
        cancel_at,
        stalled,
    )) = row
    else {
        return Ok(None);
    };

    let mut ev_stmt = conn.prepare(
        "SELECT seq, step_key, step_name, detail, status, elapsed_ms, attempt, created_at
         FROM task_events WHERE task_id = ?1 ORDER BY seq ASC",
    )?;
    let timeline: Vec<Value> = ev_stmt
        .query_map(params![task_id], |r| {
            Ok(json!({
                "seq": r.get::<_, i64>(0)?,
                "step_key": r.get::<_, String>(1)?,
                "step_name": r.get::<_, String>(2)?,
                "detail": r.get::<_, String>(3)?,
                "status": r.get::<_, String>(4)?,
                "elapsed_ms": r.get::<_, i64>(5)?,
                "attempt": r.get::<_, i32>(6)?,
                "created_at": r.get::<_, i64>(7)?,
            }))
        })?
        .filter_map(Result::ok)
        .collect();

    let mut card = json!({
        "id": task_id,
        "source": source,
        "title": title,
        "state": state,
        "step_index": step_index,
        "step_total": step_total,
        "step_name": step_name,
        "started_at": started_at,
        "finished_at": finished_at,
        "expires_at": expires_at,
        "lane": lane,
        "elapsed_ms": elapsed_ms,
        "cancel_at": cancel_at,
        "stalled": stalled != 0,
        "timeline": timeline,
    });
    if !error_code.is_empty() {
        card["error_code"] = json!(error_code);
    }
    if !control.is_empty() && control != "retry" {
        card["control"] = json!(control);
    }
    Ok(Some(card))
}

/// 匹配内置快捷指令（兼容 `/status`、`/info`、`/battery`、`/screen` 及其对应中文标题）。
pub fn match_quick_command(text: &str) -> Option<&'static QuickCommandSpec> {
    let trimmed = text.trim();
    match trimmed {
        "/status" | "/info" | "设备状态" => Some(&QUICK_COMMANDS[0]),
        "/battery" | "查看电量" | "电池状态" => Some(&QUICK_COMMANDS[1]),
        "/screen" | "截屏观察" | "截取屏幕" => Some(&QUICK_COMMANDS[2]),
        _ => None,
    }
}

/// 提交用户聊天消息并按路由规则派发快捷指令（经 `outbox` 下发旧/新 Agent）或创建 AI 大脑/随意闲聊任务。
#[allow(clippy::too_many_arguments)]
pub async fn submit_user_message(
    main: &SqliteStore,
    cipher: &SettingsCipher,
    user_id: i64,
    device_id: &str,
    raw_text: &str,
    images: Vec<super::attachments::StoredImage>,
    device_online: bool,
    retry: Option<String>,
) -> Result<SubmittedChatOutcome, ChatError> {
    let text = raw_text.trim().to_owned();
    let chars = text.chars().count();
    let has_attachments = !images.is_empty();
    let payload = has_attachments
        .then(|| json!({"attachments":images.iter().map(|img|img.card()).collect::<Vec<_>>()}));
    if (!has_attachments && chars == 0) || chars > 2000 {
        return Err(ChatError::InvalidMessage);
    }

    let settings = read_system_settings(main, cipher).await?;
    let llm_configured = !settings.llm.base_url.trim().is_empty()
        && !settings.llm.model.trim().is_empty()
        && !settings.llm.api_key.trim().is_empty();

    let payload_json = payload.map(|v| v.to_string());
    let dev = device_id.to_owned();
    let now = now_unix_ms();

    let res = main
        .write_result(move |tx| -> Result<SubmittedChatOutcome, ChatError> {
            if let Some(original)=&retry{
                let valid=tx.query_row("SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1 AND device_id=?2 AND source IN ('brain','quick','chat')
                    AND state IN ('failed','expired'))",params![original,dev],|r|r.get::<_,bool>(0)).map_err(DbError::Sqlite)?;
                if !valid{return Err(ChatError::InvalidRetry)}
                tx.execute("INSERT INTO audit_logs(user_id,device_id,action,detail_json,created_at)
                    VALUES(?1,?2,'task.retry',json_object('task_id',?3),?4)",params![user_id,dev,original,now]).map_err(DbError::Sqlite)?;
            }
            let dev_row: Option<(String, i64, i64, String, String, bool)> = tx
                .query_row(
                    "SELECT d.platform,d.is_demo,d.task_protocol,COALESCE(d.caps_hash,''),
                            COALESCE(d.caps_json,'[]'),d.conn_state IN ('online','unstable')
                     FROM devices d WHERE d.id=?1 AND (d.id='__chat__' OR d.is_demo=1 OR EXISTS(
                        SELECT 1 FROM device_credentials c WHERE c.device_id=d.id AND c.revoked_at IS NULL))",
                    params![dev],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?)),
                )
                .optional()
                .map_err(DbError::Sqlite)?;
            let Some((platform, is_demo, task_protocol, caps_hash, caps_json, connected)) = dev_row else {
                return Err(ChatError::DeviceNotFound);
            };
            let device_online = device_online && connected;

            tx.execute(
                "INSERT INTO chat_messages(device_id, sender, type, text, payload_json, created_at)
                 VALUES (?1, 'user', 'text', ?2, ?3, ?4)",
                params![dev, text, payload_json, now],
            )
            .map_err(DbError::Sqlite)?;
            let message_id = tx.last_insert_rowid();

            let mut wake_outbox = false;
            let mut brain_task_id: Option<String> = None;

            // 1. 快捷指令（使用统一指令表，兼容 Go 1.0 主名与 2.0 别名，阻止未知斜杠命令误入大模型）。
            if dev != "__chat__" && !has_attachments {
                if crate::workbench::commands::is_unknown_slash_command(&text) {
                    tx.execute(
                        "INSERT INTO chat_messages(device_id, sender, type, text, created_at)
                         VALUES (?1, 'agent', 'text', '未识别的快捷指令。支持：/battery（查电量）、/info（查设备信息）、/screenshot（截图）。', ?2)",
                        params![dev, now + 1],
                    )
                    .map_err(DbError::Sqlite)?;
                    crate::workbench::events::record_change_in_tx(tx, &dev)
                        .map_err(DbError::Sqlite)?;
                    return Ok(SubmittedChatOutcome {
                        message_id,
                        wake_outbox: false,
                        brain_task_id: None,
                    });
                }
                if let Some(cmd) = crate::workbench::commands::match_unified_quick_command(&text) {
                    if is_demo != 0 {
                        if cmd.capability == "screen.capture" {
                            tx.execute(
                                "INSERT INTO chat_messages(device_id, sender, type, text, created_at)
                                 VALUES (?1, 'agent', 'text', '模拟设备不支持截图指令。', ?2)",
                                params![dev, now + 1],
                            )
                            .map_err(DbError::Sqlite)?;
                        } else {
                            let task_id = new_task_id();
                            let expires_at = now + 5 * 60 * 1000;
                            let conn_state: String = tx
                                .query_row(
                                    "SELECT conn_state FROM devices WHERE id = ?1",
                                    params![dev],
                                    |r| r.get(0),
                                )
                                .unwrap_or_else(|_| "offline".to_owned());
                            let next_at = if conn_state == "online" {
                                now + 400
                            } else {
                                expires_at
                            };
                            tx.execute(
                                "INSERT INTO tasks(
                                    id, device_id, created_by, capability, state, step_index,
                                    created_at, expires_at, next_at, lane, step_total, step_name,
                                    source, prompt, title, last_heartbeat_at
                                 ) VALUES (?1, ?2, ?3, ?4, 'queued', 0, ?5, ?6, ?7, 'bg', 2, '等待模拟执行',
                                           'quick', ?8, ?9, ?5)",
                                params![
                                    task_id,
                                    dev,
                                    user_id,
                                    cmd.capability,
                                    now,
                                    expires_at,
                                    next_at,
                                    text,
                                    cmd.title,
                                ],
                            )
                            .map_err(DbError::Sqlite)?;
                            tx.execute(
                                "INSERT INTO chat_messages(device_id, sender, type, text, task_id, created_at)
                                 VALUES (?1, 'agent', 'task_card', '', ?2, ?3)",
                                params![dev, task_id, now + 1],
                            )
                            .map_err(DbError::Sqlite)?;
                            tx.execute(
                                "UPDATE chat_messages SET task_id = ?1 WHERE id = ?2",
                                params![task_id, message_id],
                            )
                            .map_err(DbError::Sqlite)?;
                        }
                    } else if cmd.capability == "device.info"
                        && tx
                            .query_row(
                                "SELECT EXISTS(SELECT 1 FROM device_ssh_credentials WHERE device_id = ?1)",
                                params![dev],
                                |r| r.get::<_, i64>(0),
                            )
                            .unwrap_or(0)
                            != 0
                    {
                        let (os_ver, arch): (String, String) = tx
                            .query_row(
                                "SELECT os_version, arch FROM devices WHERE id = ?1",
                                params![dev],
                                |r| Ok((r.get(0)?, r.get(1)?)),
                            )
                            .unwrap_or_default();
                        let task_id = new_task_id();
                        let card = json!({
                            "title": "设备信息",
                            "os_version": os_ver,
                            "arch": arch,
                            "helper_state": "none",
                            "desktop_state": "headless"
                        });
                        tx.execute(
                            "INSERT INTO tasks(
                                id, device_id, created_by, capability, state, step_index,
                                created_at, expires_at, started_at, finished_at, lane, step_total, step_name,
                                source, prompt, title, last_heartbeat_at
                             ) VALUES (?1, ?2, ?3, 'device.info', 'succeeded', 2, ?4, ?5, ?4, ?4, 'bg', 2, '已完成',
                                       'quick', ?6, ?7, ?4)",
                            params![task_id, dev, user_id, now, now + 60_000, text, cmd.title],
                        )
                        .map_err(DbError::Sqlite)?;
                        tx.execute(
                            "INSERT INTO chat_messages(device_id, sender, type, text, task_id, payload_json, created_at)
                             VALUES (?1, 'agent', 'status_card', '设备信息', ?2, ?3, ?4)",
                            params![dev, task_id, card.to_string(), now + 1],
                        )
                        .map_err(DbError::Sqlite)?;
                    } else if !device_online || (task_protocol < 1 &&
                        !super::commands::supports_status_query(&caps_hash,&caps_json,Some(cmd.capability))) {
                        tx.execute(
                            "INSERT INTO chat_messages(device_id, sender, type, text, created_at)
                             VALUES (?1, 'agent', 'text', '设备当前离线或未协商任务能力，无法执行快捷指令。', ?2)",
                            params![dev, now + 1],
                        )
                        .map_err(DbError::Sqlite)?;
                    } else {
                        // 对齐 Go `/battery` 5 秒防重复下发去重。
                        let duplicate_battery = cmd.capability == "device.battery"
                            && tx
                                .query_row(
                                    "SELECT EXISTS(SELECT 1 FROM tasks
                                     WHERE device_id = ?1 AND capability = 'device.battery'
                                       AND source = 'quick' AND created_at >= ?2
                                       AND state IN ('queued','dispatched','running'))",
                                    params![dev, now - 5_000],
                                    |r| r.get::<_, i64>(0),
                                )
                                .unwrap_or(0)
                                != 0;
                        if !duplicate_battery {
                            let task_id = new_task_id();
                            let expires_at = now + 5 * 60 * 1000;
                            let lane_str = match cmd.lane {
                                Lane::Ui => "ui",
                                Lane::Bg => "bg",
                            };
                            let assign = TaskAssignment {
                                task_id: task_id.clone(),
                                capability: cmd.capability.to_owned(),
                                lane: cmd.lane,
                                expires_at,
                                title: cmd.title.to_owned(),
                            };
                            let assign_seq =
                                enqueue_outbox_in_tx(tx, &dev, MessageType::TaskAssign, &assign)
                                    .map_err(DbError::Sqlite)?;
                            tx.execute(
                                "INSERT INTO tasks(
                                    id, device_id, created_by, capability, state, step_index,
                                    created_at, expires_at, lane, step_total, step_name,
                                    source, prompt, title, assign_seq, last_heartbeat_at
                                 ) VALUES (?1, ?2, ?3, ?4, 'dispatched', 0, ?5, ?6, ?7, 2, ?8,
                                           'quick', ?9, ?10, ?11, ?5)",
                                params![
                                    task_id,
                                    dev,
                                    user_id,
                                    cmd.capability,
                                    now,
                                    expires_at,
                                    lane_str,
                                    cmd.step,
                                    text,
                                    cmd.title,
                                    assign_seq as i64,
                                ],
                            )
                            .map_err(DbError::Sqlite)?;
                            append_task_event_in_tx(
                                tx,
                                &task_id,
                                "queue",
                                "任务派发",
                                "dispatched",
                                "已下发到设备",
                                0,
                                0,
                                now,
                            )
                            .map_err(DbError::Sqlite)?;
                            tx.execute(
                                "INSERT INTO chat_messages(device_id, sender, type, text, task_id, created_at)
                                 VALUES (?1, 'agent', 'task_card', '', ?2, ?3)",
                                params![dev, task_id, now + 1],
                            )
                            .map_err(DbError::Sqlite)?;
                            tx.execute(
                                "UPDATE chat_messages SET task_id = ?1 WHERE id = ?2",
                                params![task_id, message_id],
                            )
                            .map_err(DbError::Sqlite)?;
                            wake_outbox = true;
                        }
                    }
                    crate::workbench::events::record_change_in_tx(tx, &dev)
                        .map_err(DbError::Sqlite)?;
                    return Ok(SubmittedChatOutcome {
                        message_id,
                        wake_outbox,
                        brain_task_id: None,
                    });
                }
            }

            // 2. 随意闲聊（`__chat__`）或设备 AI 大脑任务。
            if dev=="__chat__" && !llm_configured {return Err(ChatError::Disabled)}
            if !llm_configured {
                tx.execute(
                    "INSERT INTO chat_messages(device_id, sender, type, text, created_at)
                     VALUES (?1, 'agent', 'text',
                             '尚未配置 AI 模型接口。请在「系统设置 → 模型接口」填写服务地址并选择模型，或使用下方快捷指令。', ?2)",
                    params![dev, now + 1],
                )
                .map_err(DbError::Sqlite)?;
            } else if dev == "__chat__" {
                let task_id = new_task_id();
                let expires_at = now + 15 * 60 * 1000;
                let prompt = if text.is_empty() {
                    "请分析用户上传的图片，并根据图片内容协助处理。".to_owned()
                } else {
                    text.clone()
                };
                tx.execute(
                    "INSERT INTO tasks(
                        id, device_id, created_by, capability, state, step_index,
                        created_at, expires_at, started_at, lane, step_total, step_name,
                        source, prompt, title, last_heartbeat_at
                     ) VALUES (?1, ?2, ?3, ?4, 'running', 0, ?5, ?6, ?5, 'bg', 1, '思考中',
                               'chat', ?7, '随意闲聊', ?5)",
                    params![
                        task_id,
                        dev,
                        user_id,
                        BRAIN_TASK_CAPABILITY,
                        now,
                        expires_at,
                        prompt,
                    ],
                )
                .map_err(DbError::Sqlite)?;
                brain_task_id = Some(task_id);
            } else if is_demo != 0 || !matches!(platform.as_str(), "windows" | "linux" | "android") {
                tx.execute(
                    "INSERT INTO chat_messages(device_id, sender, type, text, created_at)
                     VALUES (?1, 'agent', 'text', 'AI 任务需要已配对的 Windows、Linux 或 Android 执行器。', ?2)",
                    params![dev, now + 1],
                )
                .map_err(DbError::Sqlite)?;
            } else {
                let task_id = new_task_id();
                let expires_at = now + 15 * 60 * 1000;
                let prompt = if text.is_empty() {
                    "请分析用户上传的图片，并根据图片内容协助处理。".to_owned()
                } else {
                    text.clone()
                };
                let mut assign_seq: Option<i64> = None;
                if device_online && task_protocol >= 2 {
                    let assign = TaskAssignment {
                        task_id: task_id.clone(),
                        capability: BRAIN_TASK_CAPABILITY.to_owned(),
                        lane: Lane::Ui,
                        expires_at,
                        title: "AI 任务".to_owned(),
                    };
                    let seq = enqueue_outbox_in_tx(tx, &dev, MessageType::TaskAssign, &assign)
                        .map_err(DbError::Sqlite)?;
                    assign_seq = Some(seq as i64);
                    wake_outbox = true;
                }
                tx.execute(
                    "INSERT INTO tasks(
                        id, device_id, created_by, capability, state, step_index,
                        created_at, expires_at, started_at, lane, step_total, step_name,
                        source, prompt, title, assign_seq, last_heartbeat_at
                     ) VALUES (?1, ?2, ?3, ?4, 'running', 0, ?5, ?6, ?5, 'ui', 1, 'AI 分析中',
                               'brain', ?7, 'AI 任务', ?8, ?5)",
                    params![
                        task_id,
                        dev,
                        user_id,
                        BRAIN_TASK_CAPABILITY,
                        now,
                        expires_at,
                        prompt,
                        assign_seq,
                    ],
                )
                .map_err(DbError::Sqlite)?;
                append_task_event_in_tx(
                    tx,
                    &task_id,
                    "brain",
                    "AI 任务启动",
                    "succeeded",
                    "控制器大脑开始分析指令",
                    0,
                    0,
                    now,
                )
                .map_err(DbError::Sqlite)?;
                tx.execute(
                    "INSERT INTO chat_messages(device_id, sender, type, text, task_id, created_at)
                     VALUES (?1, 'agent', 'task_card', '', ?2, ?3)",
                    params![dev, task_id, now + 1],
                )
                .map_err(DbError::Sqlite)?;
                brain_task_id = Some(task_id);
            }

            let mut owner=brain_task_id.clone();
            if has_attachments && owner.is_none(){
                let id=new_task_id();
                tx.execute("INSERT INTO tasks(id,device_id,created_by,capability,state,step_index,created_at,expires_at,
                    finished_at,lane,step_total,step_name,source,prompt,title,last_heartbeat_at)
                    VALUES(?1,?2,?3,?4,'failed',0,?5,?6,?5,'ui',1,'执行失败','brain',?7,'图片分析任务',?5)",
                    params![id,dev,user_id,BRAIN_TASK_CAPABILITY,now,now+900000,text]).map_err(DbError::Sqlite)?;
                owner=Some(id);
            }
            if let Some(id)=owner {
                tx.execute("UPDATE chat_messages SET task_id=?1 WHERE id=?2",params![id,message_id]).map_err(DbError::Sqlite)?;
                for (i,image) in images.iter().enumerate(){
                    image.insert(tx,&id,&format!("user_{i}")).map_err(DbError::Sqlite)?;
                }
            }
            crate::workbench::events::record_change_in_tx(tx, &dev)
                .map_err(DbError::Sqlite)?;

            Ok(SubmittedChatOutcome {
                message_id,
                wake_outbox,
                brain_task_id,
            })
        })
        .await?;

    res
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
            crate::workbench::events::record_change_in_tx(tx, &dev)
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
        let mut stmt = tx.prepare(
            "SELECT id,control='force' FROM tasks WHERE device_id=?1 AND assign_seq IS NOT NULL
            AND state IN ('queued','dispatched','running','paused','waiting_user','cancelling')",
        )?;
        let controls = stmt
            .query_map([&dev], |row| {
                Ok(gh_protocol::TaskControl {
                    task_id: row.get(0)?,
                    force: row.get(1)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        for ctrl in controls {
            super::tasks::withdraw(tx, &dev, &ctrl)?;
        }
        super::attachments::queue_device(tx, &dev)?;
        tx.execute(
            "DELETE FROM chat_messages WHERE device_id = ?1",
            params![dev],
        )?;
        tx.execute("DELETE FROM tasks WHERE device_id=?1", [&dev])?;
        crate::workbench::events::record_change_in_tx(tx, &dev)?;
        tx.execute(
            "DELETE FROM device_llm_sessions WHERE device_id = ?1",
            params![dev],
        )?;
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
