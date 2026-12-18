//! 控制器 AI 大脑调度执行器：驱动随意闲聊、设备多轮上下文压缩、MCP 工具下发与高风险人工确认闭环。

use std::collections::HashMap;
use std::time::Duration;

use gh_protocol::{
    new_id, now_unix_ms, sha256_hex, MCPCall, MCPResult, MCPTool, MessageType, TaskDisplay,
    TaskRef, TaskState, TOOL_CONFIRM,
};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, value::RawValue, Value};

use crate::agents::outbox::enqueue_outbox_in_tx;
use crate::brain::models::PersistedLlmSession;
use crate::brain::provider::{build_response_tools, call_openai_responses};
use crate::http::session::AppState;
use crate::integrations::read_system_settings;
use crate::workbench::models::BrainTaskRecord;
use crate::workbench::reports::append_task_event_in_tx;

const MAX_BRAIN_STEPS: usize = 24;
const MAX_TOOL_WAIT_SECS: u64 = 60;
const MAX_CONFIRM_WAIT_SECS: u64 = 300;

/// 为新提交的大脑或随意闲聊任务派生异步执行协程。
pub fn spawn_brain_task(state: AppState, task_id: String) {
    tokio::spawn(async move {
        run_brain_task(state, task_id).await;
    });
}

/// 执行单条大脑或随意闲聊任务的主流程：加载会话、循环推理、下发工具、处理人工确认并写回终态。
async fn run_brain_task(state: AppState, task_id: String) {
    let Some(task) = load_brain_task_record(&state, &task_id).await else {
        return;
    };

    let settings = match read_system_settings(&state.stores.main, &state.cipher).await {
        Ok(s) => s,
        Err(err) => {
            finish_brain_failure(&state, &task, &format!("读取模型配置失败：{err}")).await;
            return;
        }
    };
    if settings.llm.base_url.trim().is_empty() || settings.llm.model.trim().is_empty() {
        finish_brain_failure(&state, &task, "尚未配置 AI 模型接口。").await;
        return;
    }

    // 随意闲聊（`__chat__`）不绑定设备工具；真实设备加载节点最新上报的 `mcp_tools` 清单。
    let device_tools: Vec<MCPTool> = if task.source == "chat" {
        Vec::new()
    } else {
        load_device_mcp_tools(&state, &task.device_id).await
    };
    let tool_risks: HashMap<String, String> = device_tools
        .iter()
        .map(|t| (t.name.clone(), t.risk_level.clone()))
        .collect();
    let (api_tools, name_map) = build_response_tools(&device_tools);

    let instructions = settings.llm.instructions.clone();
    let instructions_hash = sha256_hex(instructions.as_bytes());
    let tools_hash = sha256_hex(
        serde_json::to_string(&api_tools)
            .unwrap_or_default()
            .as_bytes(),
    );

    let mut session = load_or_reset_llm_session(
        &state,
        &task.device_id,
        &settings.llm.base_url,
        &settings.llm.model,
        &instructions_hash,
        &tools_hash,
    )
    .await;

    // 达到自动压缩阈值时截断较早对话轮次并记录 `compaction_count`。
    if settings.llm.compact_threshold > 0
        && session.last_input_tokens >= settings.llm.compact_threshold
        && session.turn_starts.len() > 2
    {
        let keep_from = session.turn_starts[session.turn_starts.len() - 2];
        if keep_from < session.input_items.len() {
            session.input_items.drain(..keep_from);
            session.turn_starts = vec![0];
            session.compaction_count += 1;
        }
    }

    session.turn_starts.push(session.input_items.len());
    session.turn_count += 1;
    session.input_items.push(json!({
        "role": "user",
        "content": task.prompt
    }));

    for step in 1..=MAX_BRAIN_STEPS {
        // 每轮前核查任务是否被暂停或取消（严格遵守人工控制指令）。
        if !wait_while_paused_or_check_active(&state, &task.id).await {
            return;
        }
        update_brain_step(&state, &task.id, step as i32, "模型推理中").await;

        let turn = match call_openai_responses(
            &settings.llm.base_url,
            &settings.llm.api_key,
            &settings.llm.model,
            &instructions,
            &session.input_items,
            &api_tools,
            &name_map,
        )
        .await
        {
            Ok(outcome) => outcome,
            Err(err) => {
                finish_brain_failure(&state, &task, &err).await;
                return;
            }
        };

        session.last_input_tokens = turn.input_tokens;
        session.last_cached_tokens = turn.cached_tokens;
        session.total_input_tokens += turn.input_tokens;
        session.total_cached_tokens += turn.cached_tokens;
        session.total_output_tokens += turn.output_tokens;

        if turn.calls.is_empty() {
            let reply = if turn.text.trim().is_empty() {
                "已完成处理。".to_owned()
            } else {
                turn.text.clone()
            };
            session.input_items.push(json!({
                "role": "assistant",
                "content": reply
            }));
            persist_llm_session(&state, &task.device_id, &session).await;
            finish_brain_success(&state, &task, &reply).await;
            return;
        }

        // 本轮包含工具调用：依次经由高风险确认门控与 `outbox` `mcp.tool_call` 发往目标节点并回填结果。
        for call in turn.calls {
            let args_str = serde_json::to_string(&call.arguments).unwrap_or_else(|_| "{}".into());
            session.input_items.push(json!({
                "type": "function_call",
                "call_id": call.call_id,
                "name": call.api_name,
                "arguments": args_str
            }));

            let is_explicit_confirm = call.tool_name == TOOL_CONFIRM;
            let is_high_risk = tool_risks
                .get(&call.tool_name)
                .is_some_and(|r| r.eq_ignore_ascii_case("high"));

            if is_explicit_confirm || (is_high_risk && !task.auto_approve) {
                let summary = call
                    .arguments
                    .get("summary")
                    .or_else(|| call.arguments.get("reason"))
                    .and_then(|v| v.as_str())
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("请求执行高风险操作：{}", call.tool_name));
                match wait_for_admin_confirmation(&state, &task, &call.tool_name, &summary).await {
                    Ok(true) => {
                        if is_explicit_confirm {
                            session.input_items.push(json!({
                                "type": "function_call_output",
                                "call_id": call.call_id,
                                "output": "{\"approved\":true}"
                            }));
                            continue;
                        }
                    }
                    Ok(false) => {
                        persist_llm_session(&state, &task.device_id, &session).await;
                        finish_brain_cancelled(&state, &task, "管理员已拒绝该高风险操作，任务已停止。").await;
                        return;
                    }
                    Err(reason) => {
                        persist_llm_session(&state, &task.device_id, &session).await;
                        finish_brain_failure(&state, &task, &reason).await;
                        return;
                    }
                }
            }

            // 向在线节点派发 `mcp.tool_call` 并等待 `mcp.tool_result` 回传。
            if task.source == "chat" {
                session.input_items.push(json!({
                    "type": "function_call_output",
                    "call_id": call.call_id,
                    "output": "{\"error\":\"随意闲聊模式不支持直接调用设备工具\"}"
                }));
                continue;
            }

            let tool_output = dispatch_and_wait_mcp_call(
                &state,
                &task,
                step as i32,
                &call.tool_name,
                &args_str,
                is_high_risk || task.auto_approve,
            )
            .await;
            session.input_items.push(json!({
                "type": "function_call_output",
                "call_id": call.call_id,
                "output": tool_output
            }));
        }

        persist_llm_session(&state, &task.device_id, &session).await;
    }

    finish_brain_failure(&state, &task, "AI 任务已达到最大推理步数限制。").await;
}

/// 读取并认领指定大脑任务元数据。
async fn load_brain_task_record(state: &AppState, task_id: &str) -> Option<BrainTaskRecord> {
    let tid = task_id.to_owned();
    let now = now_unix_ms();
    state
        .stores
        .main
        .write(move |tx| {
            let row: Option<(String, i64, String, String, String, String, i64)> = tx
                .query_row(
                    "SELECT t.device_id, t.created_by, t.source, t.prompt, t.title,
                            d.platform, d.auto_approve
                     FROM tasks t
                     JOIN devices d ON d.id = t.device_id
                     WHERE t.id = ?1 AND t.state = 'running' AND t.brain_started_at IS NULL",
                    params![tid],
                    |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                            r.get(6)?,
                        ))
                    },
                )
                .optional()?;
            let Some((device_id, user_id, source, prompt, title, platform, auto_approve)) = row
            else {
                return Ok(None);
            };
            tx.execute(
                "UPDATE tasks SET brain_started_at = ?1, last_heartbeat_at = ?1 WHERE id = ?2",
                params![now, tid],
            )?;
            Ok(Some(BrainTaskRecord {
                id: tid,
                device_id,
                user_id,
                source,
                prompt,
                title,
                platform,
                auto_approve: auto_approve != 0,
            }))
        })
        .await
        .ok()
        .flatten()
}

/// 读取设备最近上报的 `mcp_tools` JSON 工具清单。
async fn load_device_mcp_tools(state: &AppState, device_id: &str) -> Vec<MCPTool> {
    let dev = device_id.to_owned();
    let raw: Option<String> = state
        .stores
        .main
        .read(move |conn| {
            conn.query_row(
                "SELECT COALESCE(mcp_tools, '[]') FROM devices WHERE id = ?1",
                params![dev],
                |r| r.get(0),
            )
            .optional()
        })
        .await
        .ok()
        .flatten();
    raw.and_then(|s| serde_json::from_str::<Vec<MCPTool>>(&s).ok())
        .unwrap_or_default()
}

/// 加载或按模型/指令/工具变化重置设备的 `device_llm_sessions` 持久化会话。
async fn load_or_reset_llm_session(
    state: &AppState,
    device_id: &str,
    endpoint: &str,
    model: &str,
    instructions_hash: &str,
    tools_hash: &str,
) -> PersistedLlmSession {
    let dev = device_id.to_owned();
    let row: Option<(String, String, String, String, String, String, String, i64, i64, i64, i64, i64, i64, i64)> =
        state
            .stores
            .main
            .read(move |conn| {
                conn.query_row(
                    "SELECT session_id, endpoint, model, instructions_hash, tools_hash,
                            input_json, turn_starts_json, turn_count, compaction_count,
                            last_input_tokens, last_cached_tokens, total_input_tokens,
                            total_cached_tokens, total_output_tokens
                     FROM device_llm_sessions WHERE device_id = ?1",
                    params![dev],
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
                        ))
                    },
                )
                .optional()
            })
            .await
            .ok()
            .flatten();

    if let Some((
        session_id,
        saved_ep,
        saved_model,
        saved_ih,
        saved_th,
        input_json,
        turns_json,
        turn_count,
        compaction_count,
        last_input_tokens,
        last_cached_tokens,
        total_input_tokens,
        total_cached_tokens,
        total_output_tokens,
    )) = row
    {
        if saved_ep == endpoint
            && saved_model == model
            && saved_ih == instructions_hash
            && saved_th == tools_hash
        {
            let input_items = serde_json::from_str(&input_json).unwrap_or_default();
            let turn_starts = serde_json::from_str(&turns_json).unwrap_or_default();
            return PersistedLlmSession {
                session_id,
                endpoint: saved_ep,
                model: saved_model,
                instructions_hash: saved_ih,
                tools_hash: saved_th,
                input_items,
                turn_starts,
                turn_count,
                compaction_count,
                last_input_tokens,
                last_cached_tokens,
                total_input_tokens,
                total_cached_tokens,
                total_output_tokens,
            };
        }
    }

    PersistedLlmSession {
        session_id: new_id(),
        endpoint: endpoint.to_owned(),
        model: model.to_owned(),
        instructions_hash: instructions_hash.to_owned(),
        tools_hash: tools_hash.to_owned(),
        input_items: Vec::new(),
        turn_starts: Vec::new(),
        turn_count: 0,
        compaction_count: 0,
        last_input_tokens: 0,
        last_cached_tokens: 0,
        total_input_tokens: 0,
        total_cached_tokens: 0,
        total_output_tokens: 0,
    }
}

/// 将设备多轮上下文与 Token 用量回写到 `device_llm_sessions`。
async fn persist_llm_session(state: &AppState, device_id: &str, s: &PersistedLlmSession) {
    let dev = device_id.to_owned();
    let sid = s.session_id.clone();
    let ep = s.endpoint.clone();
    let model = s.model.clone();
    let ih = s.instructions_hash.clone();
    let th = s.tools_hash.clone();
    let input_json = serde_json::to_string(&s.input_items).unwrap_or_else(|_| "[]".into());
    let turns_json = serde_json::to_string(&s.turn_starts).unwrap_or_else(|_| "[]".into());
    let tc = s.turn_count;
    let cc = s.compaction_count;
    let lin = s.last_input_tokens;
    let lca = s.last_cached_tokens;
    let tin = s.total_input_tokens;
    let tca = s.total_cached_tokens;
    let tout = s.total_output_tokens;
    let now = now_unix_ms();

    let _ = state
        .stores
        .main
        .write(move |tx| {
            tx.execute(
                "INSERT INTO device_llm_sessions(
                    device_id, session_id, endpoint, model, instructions_hash, tools_hash,
                    input_json, turn_starts_json, turn_count, compaction_count,
                    last_input_tokens, last_cached_tokens, total_input_tokens,
                    total_cached_tokens, total_output_tokens, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
                 ON CONFLICT(device_id) DO UPDATE SET
                    session_id = excluded.session_id,
                    endpoint = excluded.endpoint,
                    model = excluded.model,
                    instructions_hash = excluded.instructions_hash,
                    tools_hash = excluded.tools_hash,
                    input_json = excluded.input_json,
                    turn_starts_json = excluded.turn_starts_json,
                    turn_count = excluded.turn_count,
                    compaction_count = excluded.compaction_count,
                    last_input_tokens = excluded.last_input_tokens,
                    last_cached_tokens = excluded.last_cached_tokens,
                    total_input_tokens = excluded.total_input_tokens,
                    total_cached_tokens = excluded.total_cached_tokens,
                    total_output_tokens = excluded.total_output_tokens,
                    updated_at = excluded.updated_at",
                params![dev, sid, ep, model, ih, th, input_json, turns_json, tc, cc, lin, lca, tin, tca, tout, now],
            )?;
            Ok(())
        })
        .await;
}

/// 若任务被暂停则阻塞等待恢复，若任务已取消或结束则返回 `false`。
async fn wait_while_paused_or_check_active(state: &AppState, task_id: &str) -> bool {
    loop {
        let tid = task_id.to_owned();
        let st: Option<String> = state
            .stores
            .main
            .read(move |conn| {
                conn.query_row("SELECT state FROM tasks WHERE id = ?1", params![tid], |r| {
                    r.get(0)
                })
                .optional()
            })
            .await
            .ok()
            .flatten();
        match st.as_deref() {
            Some("running") => return true,
            Some("paused") => tokio::time::sleep(Duration::from_millis(350)).await,
            _ => return false,
        }
    }
}

/// 更新大脑任务当前步号与步骤名称并刷新心跳。
async fn update_brain_step(state: &AppState, task_id: &str, step_index: i32, step_name: &str) {
    let tid = task_id.to_owned();
    let name = step_name.to_owned();
    let now = now_unix_ms();
    let _ = state
        .stores
        .main
        .write(move |tx| {
            tx.execute(
                "UPDATE tasks SET step_index = ?1, step_name = ?2, last_heartbeat_at = ?3 WHERE id = ?4",
                params![step_index, name, now, tid],
            )?;
            Ok(())
        })
        .await;
}

/// 创建高风险操作确认卡片并等待管理员在前端点击批准或拒绝。
async fn wait_for_admin_confirmation(
    state: &AppState,
    task: &BrainTaskRecord,
    risk_action: &str,
    summary: &str,
) -> Result<bool, String> {
    let conf_id = new_id();
    let cid_db = conf_id.clone();
    let tid = task.id.clone();
    let dev = task.device_id.clone();
    let sum = summary.to_owned();
    let act = risk_action.to_owned();
    let now = now_unix_ms();

    state
        .stores
        .main
        .write(move |tx| {
            tx.execute(
                "INSERT INTO confirmations(id, task_id, summary, decision, created_at, target_device_id)
                 VALUES (?1, ?2, ?3, 'pending', ?4, ?5)",
                params![cid_db, tid, sum, now, dev],
            )?;
            tx.execute(
                "UPDATE tasks SET state = 'waiting_user', step_name = '等待管理员确认' WHERE id = ?1",
                params![tid],
            )?;
            let card = json!({
                "id": cid_db,
                "task_id": tid,
                "summary": sum,
                "risk_action": act,
                "decision": "pending"
            })
            .to_string();
            tx.execute(
                "INSERT INTO chat_messages(device_id, sender, type, text, task_id, payload_json, created_at)
                 VALUES (?1, 'agent', 'confirm_card', '', ?2, ?3, ?4)",
                params![dev, tid, card, now],
            )?;
            tx.execute(
                "INSERT INTO browser_events(device_id) VALUES (?1)",
                params![dev],
            )?;
            Ok(())
        })
        .await
        .map_err(|e| format!("创建确认记录失败：{e}"))?;
    state.events.device_changed(task.device_id.clone());

    let deadline = tokio::time::Instant::now() + Duration::from_secs(MAX_CONFIRM_WAIT_SECS);
    while tokio::time::Instant::now() < deadline {
        let cid_q = conf_id.clone();
        let dec: Option<String> = state
            .stores
            .main
            .read(move |conn| {
                conn.query_row(
                    "SELECT decision FROM confirmations WHERE id = ?1",
                    params![cid_q],
                    |r| r.get(0),
                )
                .optional()
            })
            .await
            .ok()
            .flatten();
        match dec.as_deref() {
            Some("approved") => return Ok(true),
            Some("denied" | "cancelled") => return Ok(false),
            _ => tokio::time::sleep(Duration::from_millis(350)).await,
        }
    }
    Err("等待管理员确认超时。".into())
}

/// 将单次 MCP 工具调用写入 `brain_calls` 与 `outbox`，唤醒节点并等待 `mcp.tool_result` 返回。
async fn dispatch_and_wait_mcp_call(
    state: &AppState,
    task: &BrainTaskRecord,
    step_index: i32,
    tool_name: &str,
    args_json: &str,
    approved: bool,
) -> String {
    if state.hub.get_peer(&task.device_id).is_none() {
        return json!({ "error": "目标设备当前离线，无法执行工具调用。" }).to_string();
    }
    let call_id = new_id();
    let raw_args = RawValue::from_string(args_json.to_owned())
        .unwrap_or_else(|_| RawValue::from_string("{}".into()).expect("valid empty json"));
    let mcp_call = MCPCall {
        call_id: call_id.clone(),
        task_id: task.id.clone(),
        tool_name: tool_name.to_owned(),
        arguments: raw_args,
        display: TaskDisplay {
            task_id: task.id.clone(),
            title: task.title.clone(),
            step_index,
            step_total: MAX_BRAIN_STEPS as i32,
            step_name: format!("调用工具：{tool_name}"),
            state: TaskState::Running,
        },
        approved,
        window_id: String::new(),
    };

    let dev = task.device_id.clone();
    let tid = task.id.clone();
    let cid = call_id.clone();
    let tname = tool_name.to_owned();
    let now = now_unix_ms();
    if state
        .stores
        .main
        .write(move |tx| {
            tx.execute(
                "INSERT INTO brain_calls(id, task_id, tool, created_at) VALUES (?1, ?2, ?3, ?4)",
                params![cid, tid, tname, now],
            )?;
            enqueue_outbox_in_tx(tx, &dev, MessageType::McpToolCall, &mcp_call)?;
            append_task_event_in_tx(
                tx,
                &tid,
                "tool",
                &format!("调用 {tname}"),
                "running",
                &format!("已下发工具调用 {tname}"),
                0,
                0,
                now,
            )?;
            Ok(())
        })
        .await
        .is_err()
    {
        return json!({ "error": "工具调用入队失败。" }).to_string();
    }
    state.hub.wake_outbox(&task.device_id);
    state.events.device_changed(task.device_id.clone());

    let deadline = tokio::time::Instant::now() + Duration::from_secs(MAX_TOOL_WAIT_SECS);
    while tokio::time::Instant::now() < deadline {
        if !wait_while_paused_or_check_active(state, &task.id).await {
            return json!({ "error": "任务已被取消。" }).to_string();
        }
        let cid_q = call_id.clone();
        let res_opt: Option<Option<String>> = state
            .stores
            .main
            .read(move |conn| {
                conn.query_row(
                    "SELECT result_json FROM brain_calls WHERE id = ?1",
                    params![cid_q],
                    |r| r.get(0),
                )
                .optional()
            })
            .await
            .ok()
            .flatten();
        if let Some(Some(result_raw)) = res_opt {
            if let Ok(mcp_res) = serde_json::from_str::<MCPResult>(&result_raw) {
                if !mcp_res.attachment_id.is_empty() {
                    publish_brain_media_card(state, &task.device_id, &task.id, &mcp_res.attachment_id)
                        .await;
                }
                if !mcp_res.error.is_empty() {
                    return json!({ "error": mcp_res.error }).to_string();
                }
                if let Some(data) = mcp_res.data {
                    return data.get().to_owned();
                }
                return json!({ "ok": true, "attachment_id": mcp_res.attachment_id }).to_string();
            }
            return result_raw;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }

    json!({ "error": format!("等待节点返回工具 `{tool_name}` 结果超时。") }).to_string()
}

/// 当大脑工具调用产出截图附件时向聊天流插入可见的媒体卡片。
async fn publish_brain_media_card(state: &AppState, device_id: &str, task_id: &str, att_id: &str) {
    let dev = device_id.to_owned();
    let tid = task_id.to_owned();
    let aid = att_id.to_owned();
    let now = now_unix_ms();
    let _ = state
        .stores
        .main
        .write(move |tx| {
            let info: Option<(String, i64)> = tx
                .query_row(
                    "SELECT name, size FROM attachments WHERE id = ?1",
                    params![aid],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let (name, size) = info.unwrap_or_else(|| (format!("{aid}.jpg"), 0));
            let payload = json!({ "id": aid, "name": name, "size": size }).to_string();
            tx.execute(
                "INSERT INTO chat_messages(device_id, sender, type, text, task_id, payload_json, created_at)
                 VALUES (?1, 'agent', 'media', '', ?2, ?3, ?4)",
                params![dev, tid, payload, now],
            )?;
            Ok(())
        })
        .await;
    state.events.device_changed(device_id.to_owned());
}

/// 标记大脑任务成功完成、写入最终文本回复，并在节点在线时发送 `mcp.task_finish`。
async fn finish_brain_success(state: &AppState, task: &BrainTaskRecord, reply_text: &str) {
    let dev = task.device_id.clone();
    let tid = task.id.clone();
    let text = reply_text.to_owned();
    let notify_agent = task.source == "brain" && state.hub.get_peer(&task.device_id).is_some();
    let now = now_unix_ms();

    let _ = state
        .stores
        .main
        .write(move |tx| {
            tx.execute(
                "UPDATE tasks SET state = 'succeeded', step_name = '已完成', finished_at = ?1, last_heartbeat_at = ?1
                 WHERE id = ?2",
                params![now, tid],
            )?;
            if notify_agent {
                let _ = enqueue_outbox_in_tx(
                    tx,
                    &dev,
                    MessageType::McpTaskFinish,
                    &TaskRef {
                        task_id: tid.clone(),
                    },
                );
            }
            let _ = append_task_event_in_tx(tx, &tid, "finish", "完成", "succeeded", "AI 任务执行完成", 0, 0, now);
            tx.execute(
                "INSERT INTO chat_messages(device_id, sender, type, text, task_id, created_at)
                 VALUES (?1, 'agent', 'text', ?2, ?3, ?4)",
                params![dev, text, tid, now],
            )?;
            tx.execute(
                "INSERT INTO browser_events(device_id) VALUES (?1)",
                params![dev],
            )?;
            Ok(())
        })
        .await;
    if notify_agent {
        state.hub.wake_outbox(&task.device_id);
    }
    state.events.device_changed(task.device_id.clone());
}

/// 标记大脑任务因人工拒绝而取消并向对话页写入说明，同时通知在线节点释放执行槽位。
async fn finish_brain_cancelled(state: &AppState, task: &BrainTaskRecord, reason: &str) {
    let dev = task.device_id.clone();
    let tid = task.id.clone();
    let text = reason.to_owned();
    let notify_agent = task.source == "brain" && state.hub.get_peer(&task.device_id).is_some();
    let now = now_unix_ms();
    let _ = state
        .stores
        .main
        .write(move |tx| {
            tx.execute(
                "UPDATE tasks SET state = 'cancelled', step_name = '已取消', finished_at = ?1 WHERE id = ?2",
                params![now, tid],
            )?;
            if notify_agent {
                let _ = enqueue_outbox_in_tx(
                    tx,
                    &dev,
                    MessageType::McpTaskFinish,
                    &TaskRef {
                        task_id: tid.clone(),
                    },
                );
            }
            tx.execute(
                "INSERT INTO chat_messages(device_id, sender, type, text, task_id, created_at)
                 VALUES (?1, 'agent', 'text', ?2, ?3, ?4)",
                params![dev, text, tid, now],
            )?;
            tx.execute(
                "INSERT INTO browser_events(device_id) VALUES (?1)",
                params![dev],
            )?;
            Ok(())
        })
        .await;
    if notify_agent {
        state.hub.wake_outbox(&task.device_id);
    }
    state.events.device_changed(task.device_id.clone());
}

/// 标记大脑任务执行失败并写入清晰错误信息（绝不静默卡死），同时通知在线节点释放执行槽位。
async fn finish_brain_failure(state: &AppState, task: &BrainTaskRecord, err_msg: &str) {
    let dev = task.device_id.clone();
    let tid = task.id.clone();
    let text = err_msg.to_owned();
    let notify_agent = task.source == "brain" && state.hub.get_peer(&task.device_id).is_some();
    let now = now_unix_ms();
    let _ = state
        .stores
        .main
        .write(move |tx| {
            tx.execute(
                "UPDATE tasks SET state = 'failed', step_name = '执行失败', error_code = 'E_BRAIN_FAILED', finished_at = ?1
                 WHERE id = ?2",
                params![now, tid],
            )?;
            if notify_agent {
                let _ = enqueue_outbox_in_tx(
                    tx,
                    &dev,
                    MessageType::McpTaskFinish,
                    &TaskRef {
                        task_id: tid.clone(),
                    },
                );
            }
            let _ = append_task_event_in_tx(tx, &tid, "error", "失败", "failed", &text, 0, 0, now);
            tx.execute(
                "INSERT INTO chat_messages(device_id, sender, type, text, task_id, created_at)
                 VALUES (?1, 'agent', 'text', ?2, ?3, ?4)",
                params![dev, text, tid, now],
            )?;
            tx.execute(
                "INSERT INTO browser_events(device_id) VALUES (?1)",
                params![dev],
            )?;
            Ok(())
        })
        .await;
    if notify_agent {
        state.hub.wake_outbox(&task.device_id);
    }
    state.events.device_changed(task.device_id.clone());
}
