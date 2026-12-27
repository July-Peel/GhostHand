//! One-shot MCP grants use the existing authenticated workbench decision route.
//! Pending cards are projected into the current view only, never into chat history.
use crate::AppState;
use gh_protocol::*;
use rusqlite::{params, OptionalExtension};
use serde_json::Value;

pub(crate) fn manual(name: &str, args: &Value) -> bool {
    let cookie = |a: &Value| matches!(a["action"].as_str(), Some("cookie_get" | "cookie_set"));
    matches!(name, TOOL_CLIPBOARD | TOOL_BROWSER_EVAL)
        || (name == TOOL_BROWSER_ACT
            && (cookie(args)
                || args["steps"]
                    .as_array()
                    .is_some_and(|s| s.iter().any(cookie))))
        || (name == TOOL_TTS_SPEAK && args["from_clipboard"] == true)
}

pub(crate) fn protected(name: &str, args: &Value) -> bool {
    manual(name, args)
        || match name {
            TOOL_SHELL_EXEC | TOOL_SCRIPT_RUN | TOOL_FS_WRITE | TOOL_TERMINAL_OPEN
            | TOOL_OBSERVE | TOOL_CLICK | TOOL_INPUT | TOOL_KEY | TOOL_SCROLL | TOOL_LAUNCH
            | TOOL_WINDOW_CONTROL => true,
            TOOL_FS_MANAGE => !matches!(args["action"].as_str(), Some("stat" | "search")),
            TOOL_DESKTOP_RDP => args["action"] != "preflight",
            TOOL_DEVICE_OPS => args["action"] != "history",
            TOOL_PROCESS_MANAGE => args["action"] != "service_status",
            TOOL_BROWSER_EXT_MANAGE => args["action"] != "status",
            TOOL_BROWSER_ACT | TOOL_BROWSER_TABS => {
                args.get("steps").is_some()
                    || !matches!(
                        args["action"].as_str(),
                        Some(
                            "list"
                                | "inspect"
                                | "list_frames"
                                | "wait"
                                | "exists"
                                | "get_title"
                                | "get_url"
                                | "get_rect"
                        )
                    )
            }
            TOOL_POWER_SCREEN => matches!(
                args["action"].as_str(),
                Some("screen_off" | "lock_workstation")
            ),
            TOOL_TTS_SPEAK => {
                args.get("file_path").is_some() || args.get("save_audio_path").is_some()
            }
            TOOL_MUSIC_DOWNLOAD => args["overwrite"] == true,
            _ => false,
        }
}

struct Pending {
    state: AppState,
    task: String,
    dev: String,
}

impl Drop for Pending {
    fn drop(&mut self) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let (state, task, dev) = (self.state.clone(), self.task.clone(), self.dev.clone());
        handle.spawn(async move {
            let device = dev.clone();
            let _ = state
                .stores
                .main
                .write(move |tx| {
                    tx.execute(
                        "DELETE FROM tasks WHERE id=?1 AND source='mcp_approval'",
                        [task],
                    )?;
                    crate::workbench::events::record_change_in_tx(tx, &device)?;
                    Ok(())
                })
                .await;
            state.events.device_changed(dev);
        });
    }
}

pub(super) async fn authorize(
    state: &AppState,
    user: i64,
    device: &Value,
    name: &str,
    args: &Value,
) -> Result<bool, String> {
    let id = device["id"].as_str().ok_or("设备不存在。")?;
    let generation = device["capability_generation"]
        .as_u64()
        .ok_or("目标设备未就绪。")?;
    let external = external_tool_name(name);
    if !device["tools"]
        .as_array()
        .is_some_and(|v| v.iter().any(|n| n.as_str() == Some(external.as_str())))
    {
        return Err("目标设备未声明该工具。".into());
    }
    let policy = device["auto_approve"] == true;
    if !protected(name, args) {
        return Ok(false);
    }
    if !policy {
        let guard = Pending {
            state: state.clone(),
            task: crate::workbench::reports::new_task_id(),
            dev: id.into(),
        };
        let task = guard.task.clone();
        let dev = id.to_owned();
        let cid = new_id();
        let confirm = cid.clone();
        let action = name.to_owned();
        let detail = crate::brain::chat_plan::safe_approval_text(
            &crate::brain::chat_plan::approval_arguments(args).to_string(),
        );
        let summary = format!("外部 MCP 请求执行 {name} {detail}");
        let mut changes = state.stores.main.subscribe_changes();
        let created=state.stores.main.write(move|tx|{
            let now=now_unix_ms();
            if !tx.query_row("SELECT EXISTS(SELECT 1 FROM device_credentials WHERE device_id=?1 AND revoked_at IS NULL)
                 AND (SELECT count(*) FROM tasks WHERE device_id=?1 AND source='mcp_approval' AND state='waiting_user' AND expires_at>?2)<8",
                 params![dev,now],|r|r.get::<_,bool>(0))? {return Ok(false);}
            tx.execute("INSERT INTO tasks(id,device_id,created_by,capability,state,created_at,expires_at,source)
                VALUES(?1,?2,?3,?4,'waiting_user',?5,?6,'mcp_approval')",
                params![task,dev,user,action,now,now+120_000])?;
            tx.execute("INSERT INTO confirmations(id,task_id,summary,decision,created_at,target_device_id)
                VALUES(?1,?2,?3,'pending',?4,?5)",params![confirm,task,summary,now,dev])?;
            crate::workbench::events::record_change_in_tx(tx,&dev)?;
            Ok(true)
        }).await.map_err(|_|"无法登记 MCP 确认。")?;
        if !created {
            return Err("设备不可用或待审批请求过多。".into());
        }
        state.events.device_changed(id.to_owned());
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(120);
        loop {
            let confirm = cid.clone();
            let task = guard.task.clone();
            let decision=state.stores.main.read(move|db|db.query_row(
                "SELECT c.decision FROM confirmations c JOIN tasks t ON t.id=c.task_id
                 WHERE c.id=?1 AND t.id=?2 AND t.source='mcp_approval' AND t.expires_at>?3
                 AND ((t.state='waiting_user' AND c.decision='pending') OR (t.state='running' AND c.decision='approved'))",
                 params![confirm,task,now_unix_ms()],|r|r.get::<_,String>(0)).optional())
                .await.map_err(|_|"无法读取 MCP 确认。")?;
            match decision.as_deref() {
                Some("approved") => break,
                Some("pending") => {}
                _ => return Err("管理员已拒绝或请求已过期（E_CANCELLED）。".into()),
            }
            if tokio::time::Instant::now() >= deadline {
                return Err("工作台确认超时（E_TIMEOUT）。".into());
            }
            tokio::select! {
                res = changes.recv() => {
                    if matches!(res, Err(tokio::sync::broadcast::error::RecvError::Closed)) {
                        return Err("服务正在关闭（E_CANCELLED）。".into());
                    }
                },
                _ = tokio::time::sleep_until(deadline) => return Err("工作台确认超时（E_TIMEOUT）。".into()),
            }
        }
    }
    let visible = super::mcp::devices(state)
        .await
        .map_err(|_| "无法核验设备。")?;
    let current = visible
        .iter()
        .find(|d| d["id"] == id)
        .ok_or("设备已撤销。")?;
    if current["capability_generation"] != generation
        || current["ssh_managed"] != device["ssh_managed"]
        || !current["tools"]
            .as_array()
            .is_some_and(|v| v.iter().any(|n| n.as_str() == Some(external.as_str())))
        || (policy && current["auto_approve"] != true)
    {
        return Err("连接或授权发生变化，请重新确认。".into());
    }
    Ok(true)
}

/// 服务端直接执行的设备运维/RDP 工具审批门控（不要求工具出现在设备 `caps.report` 清单中）。
pub(super) async fn authorize_server_tool(
    state: &AppState,
    user: i64,
    device: &Value,
    name: &str,
    args: &Value,
) -> Result<bool, String> {
    let id = device["id"].as_str().ok_or("设备不存在。")?;
    let policy = device["auto_approve"] == true;
    if !protected(name, args) {
        return Ok(false);
    }
    if !policy {
        let guard = Pending {
            state: state.clone(),
            task: crate::workbench::reports::new_task_id(),
            dev: id.into(),
        };
        let task = guard.task.clone();
        let dev = id.to_owned();
        let cid = new_id();
        let confirm = cid.clone();
        let action = name.to_owned();
        let detail = crate::brain::chat_plan::safe_approval_text(
            &crate::brain::chat_plan::approval_arguments(args).to_string(),
        );
        let summary = format!("外部 MCP 请求执行 {name} {detail}");
        let mut changes = state.stores.main.subscribe_changes();
        let created=state.stores.main.write(move|tx|{
            let now=now_unix_ms();
            if !tx.query_row("SELECT EXISTS(SELECT 1 FROM device_credentials WHERE device_id=?1 AND revoked_at IS NULL)
                 AND (SELECT count(*) FROM tasks WHERE device_id=?1 AND source='mcp_approval' AND state='waiting_user' AND expires_at>?2)<8",
                 params![dev,now],|r|r.get::<_,bool>(0))? {return Ok(false);}
            tx.execute("INSERT INTO tasks(id,device_id,created_by,capability,state,created_at,expires_at,source)
                VALUES(?1,?2,?3,?4,'waiting_user',?5,?6,'mcp_approval')",
                params![task,dev,user,action,now,now+120_000])?;
            tx.execute("INSERT INTO confirmations(id,task_id,summary,decision,created_at,target_device_id)
                VALUES(?1,?2,?3,'pending',?4,?5)",params![confirm,task,summary,now,dev])?;
            crate::workbench::events::record_change_in_tx(tx,&dev)?;
            Ok(true)
        }).await.map_err(|_|"无法登记 MCP 确认。")?;
        if !created {
            return Err("设备不可用或待审批请求过多。".into());
        }
        state.events.device_changed(id.to_owned());
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(120);
        loop {
            let confirm = cid.clone();
            let task = guard.task.clone();
            let decision=state.stores.main.read(move|db|db.query_row(
                "SELECT c.decision FROM confirmations c JOIN tasks t ON t.id=c.task_id
                 WHERE c.id=?1 AND t.id=?2 AND t.source='mcp_approval' AND t.expires_at>?3
                 AND ((t.state='waiting_user' AND c.decision='pending') OR (t.state='running' AND c.decision='approved'))",
                 params![confirm,task,now_unix_ms()],|r|r.get::<_,String>(0)).optional())
                .await.map_err(|_|"无法读取 MCP 确认。")?;
            match decision.as_deref() {
                Some("approved") => break,
                Some("pending") => {}
                _ => return Err("管理员已拒绝或请求已过期（E_CANCELLED）。".into()),
            }
            if tokio::time::Instant::now() >= deadline {
                return Err("工作台确认超时（E_TIMEOUT）。".into());
            }
            tokio::select! {
                res = changes.recv() => {
                    if matches!(res, Err(tokio::sync::broadcast::error::RecvError::Closed)) {
                        return Err("服务正在关闭（E_CANCELLED）。".into());
                    }
                },
                _ = tokio::time::sleep_until(deadline) => return Err("工作台确认超时（E_TIMEOUT）。".into()),
            }
        }
    }
    let visible = super::mcp::devices(state)
        .await
        .map_err(|_| "无法核验设备。")?;
    let current = visible
        .iter()
        .find(|d| d["id"] == id)
        .ok_or("设备已撤销。")?;
    if current["ssh_managed"] != device["ssh_managed"]
        || (policy && current["auto_approve"] != true)
    {
        return Err("连接或授权发生变化，请重新确认。".into());
    }
    Ok(true)
}
