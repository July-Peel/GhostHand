//! Authenticated MCP inventory and status resources. Only expose registered, non-revoked devices.
use crate::agents::inventory::FREE_CHAT_DEVICE_ID;
use crate::db::{DbError, SqliteStore};
use crate::AppState;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use tokio::sync::{mpsc, Mutex};

#[derive(Default, Deserialize)]
pub struct McpQuery {
    #[serde(default)]
    pub device: String,
    #[serde(default, alias = "sessionId")]
    pub sessionid: String,
}

type StreamEntry = (i64, String, mpsc::Sender<String>);

#[derive(Default)]
pub(crate) struct McpStreams(Mutex<HashMap<String, StreamEntry>>);

impl McpStreams {
    pub async fn subscribe(
        &self,
        user: i64,
        device: String,
    ) -> Option<(String, mpsc::Receiver<String>)> {
        let mut streams = self.0.lock().await;
        streams.retain(|_, entry| !entry.2.is_closed());
        if streams.len() >= 128 {
            return None;
        }
        let (sender, receiver) = mpsc::channel(16);
        let id = gh_protocol::new_id();
        streams.insert(id.clone(), (user, device, sender));
        Some((id, receiver))
    }

    pub async fn close(&self, user: i64, id: &str) -> bool {
        let mut streams = self.0.lock().await;
        if streams.get(id).is_some_and(|entry| entry.0 == user) {
            streams.remove(id);
            true
        } else {
            false
        }
    }

    pub async fn close_user(&self, user: i64) {
        self.0.lock().await.retain(|_, entry| entry.0 != user);
    }

    pub async fn sender(&self, user: i64, id: &str) -> Option<(String, mpsc::Sender<String>)> {
        let streams = self.0.lock().await;
        let (owner, target, tx) = streams.get(id)?;
        (*owner == user && !tx.is_closed()).then(|| (target.clone(), tx.clone()))
    }
}

pub(crate) async fn devices(main: &SqliteStore) -> Result<Vec<Value>, DbError> {
    main.read(|db|{
        let mut stmt=db.prepare("SELECT d.id,d.name,d.platform,d.arch,d.os_version,d.group_name,d.conn_state,
            d.helper_state,d.desktop_state,CASE WHEN EXISTS (SELECT 1 FROM tasks t WHERE t.device_id=d.id AND t.state='waiting_user')
            THEN 'waiting_user' WHEN EXISTS(SELECT 1 FROM tasks t WHERE t.device_id=d.id AND t.state IN ('running','paused','cancelling'))
            THEN 'running' ELSE 'idle' END,d.battery_pct,d.charging,d.last_seen_at,d.task_protocol>=1,d.auto_approve,
            EXISTS(SELECT 1 FROM device_ssh_credentials s WHERE s.device_id=d.id),
            d.task_protocol>=2 AND d.conn_state IN ('online','unstable') AND json_array_length(d.mcp_tools)>0
            FROM devices d JOIN device_credentials c ON c.device_id=d.id
            WHERE d.id<>?1 AND d.is_demo=0 AND c.revoked_at IS NULL
            ORDER BY CASE d.conn_state WHEN 'online' THEN 0 WHEN 'unstable' THEN 1 WHEN 'sleeping' THEN 2 ELSE 3 END,
            d.group_name,d.name,d.id")?;
        let rows=stmt.query_map([FREE_CHAT_DEVICE_ID],|r|Ok(json!({
            "id":r.get::<_,String>(0)?,"name":r.get::<_,String>(1)?,"platform":r.get::<_,String>(2)?,
            "arch":r.get::<_,String>(3)?,"os_version":r.get::<_,String>(4)?,"group":r.get::<_,String>(5)?,
            "conn_state":r.get::<_,String>(6)?,"helper_state":r.get::<_,String>(7)?,"desktop_state":r.get::<_,String>(8)?,
            "task_state":r.get::<_,String>(9)?,"battery_pct":r.get::<_,Option<i32>>(10)?,"charging":r.get::<_,Option<bool>>(11)?,
            "last_seen_at":r.get::<_,i64>(12)?,"task_protocol":r.get::<_,bool>(13)?,"is_demo":false,
            "auto_approve":r.get::<_,bool>(14)?,"ssh_managed":r.get::<_,bool>(15)?,"mcp_ready":r.get::<_,bool>(16)?
        })))?;
        rows.collect()
    }).await
}

fn find<'a>(list: &'a [Value], target: &str) -> Option<&'a Value> {
    if target.is_empty() || target.len() > 80 {
        return None;
    }
    if let Some(item) = list.iter().find(|d| d["id"] == target) {
        return Some(item);
    }
    let mut matching = list.iter().filter(|d| d["name"] == target);
    let first = matching.next()?;
    matching.next().is_none().then_some(first)
}

fn tool_result(v: Value) -> Value {
    json!({"content":[{"type":"text","text":v.to_string()}],"structuredContent":v})
}
fn tool_error(msg: &str) -> Value {
    json!({"isError":true,"content":[{"type":"text","text":msg}]})
}

pub async fn handle_mcp_jsonrpc(
    state: &AppState,
    user: i64,
    body: Value,
    device: &str,
) -> Option<Value> {
    let main = &state.stores.main;
    let id = body.get("id").cloned().unwrap_or(Value::Null);
    let error = |code: i32, msg: &str| {
        Some(json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":msg}}))
    };
    let method = body["method"].as_str().unwrap_or_default();
    if body["jsonrpc"] != "2.0"
        || method.is_empty()
        || !(id.is_null() || id.is_string() || id.is_number())
    {
        return error(-32600, "Invalid Request");
    }
    if body.get("id").is_none() {
        return None;
    }
    let params = &body["params"];
    if !params.is_null() && !params.is_object() {
        return error(-32602, "Invalid params");
    }
    let result = match method {
        "initialize" => {
            let ver = match params["protocolVersion"].as_str() {
                Some(s @ ("2024-11-05" | "2025-03-26" | "2025-06-18" | "2025-11-25")) => s,
                _ => "2025-06-18",
            };
            json!({"protocolVersion":ver,"serverInfo":{"name":"ghosthand","version":env!("CARGO_PKG_VERSION")},
                "capabilities":{"tools":{},"resources":{}}})
        }
        "ping" => json!({}),
        "tools/list" => {
            let require_device = device.is_empty();
            let tools: Vec<Value> = gh_protocol::canonical_external_tools()
                .iter()
                .map(|spec| gh_protocol::build_addressed_tool_json(spec, require_device))
                .collect();
            json!({ "tools": tools })
        }
        "resources/templates/list" => {
            let templates: Vec<Value> = gh_protocol::CANONICAL_DEVICE_RESOURCES
                .iter()
                .map(|res| {
                    json!({
                        "uriTemplate": format!("ghosthand://device/{{device_id}}/{}", res.suffix),
                        "name": res.name,
                        "mimeType": res.mime_type
                    })
                })
                .collect();
            json!({ "resourceTemplates": templates })
        }
        "resources/list" => {
            let list = if device.is_empty() {
                vec![]
            } else {
                let Ok(devs) = devices(main).await else {
                    return error(-32603, "读取设备列表失败。");
                };
                if let Some(d) = find(&devs, device) {
                    let dev_id = d["id"].as_str().unwrap_or_default();
                    let advertised = load_device_advertised_resources(main, dev_id).await;
                    let audio_ok = matches!(d["platform"].as_str(), Some("windows" | "android"))
                        && d["ssh_managed"] != true;
                    gh_protocol::CANONICAL_DEVICE_RESOURCES
                        .iter()
                        .filter(|res| {
                            res.suffix == "status"
                                || (res.suffix == "audio" && audio_ok)
                                || advertised.iter().any(|u| u.ends_with(&format!("/{}", res.suffix)))
                        })
                        .map(|res| {
                            json!({
                                "uri": format!("ghosthand://device/{}", res.suffix),
                                "name": res.name,
                                "mimeType": res.mime_type
                            })
                        })
                        .collect()
                } else {
                    vec![]
                }
            };
            json!({ "resources": list })
        }
        "resources/read" => {
            let uri = params["uri"].as_str().unwrap_or_default();
            let (target, res_spec) = match gh_protocol::parse_device_resource_uri(uri, device) {
                Ok(parsed) => parsed,
                Err(msg) => return error(-32002, msg),
            };
            let Ok(list) = devices(main).await else {
                return error(-32603, "读取设备列表失败。");
            };
            let Some(dev_obj) = find(&list, &target) else {
                return error(-32002, "资源不可用。");
            };
            if !device.is_empty() && find(&list, device) != Some(dev_obj) {
                return error(-32002, "资源不可用。");
            }
            let dev_id = dev_obj["id"].as_str().unwrap_or_default();
            match res_spec.suffix {
                "status" => {
                    let mut payload = dev_obj.clone();
                    if let Some(obj) = payload.as_object_mut() {
                        obj.insert(
                            "source".into(),
                            json!(if state.hub.get_peer(dev_id).is_some() {
                                "connected_snapshot"
                            } else {
                                "last_reported_snapshot"
                            }),
                        );
                    }
                    json!({
                        "contents": [{
                            "uri": uri,
                            "mimeType": res_spec.mime_type,
                            "text": payload.to_string()
                        }]
                    })
                }
                "audio" => {
                    if !matches!(dev_obj["platform"].as_str(), Some("windows" | "android"))
                        || dev_obj["ssh_managed"] == true
                    {
                        return error(-32002, "该设备不支持音频与朗读状态资源。");
                    }
                    let music_state = music_request(
                        state,
                        user,
                        dev_id,
                        "music.control",
                        json!({ "action": "status" }),
                    )
                    .await
                    .unwrap_or_else(|e| json!({ "available": false, "error": e }));
                    let tts_cfg = crate::music::load_effective_tts_config(main, dev_id)
                        .await
                        .ok()
                        .map(|c| {
                            json!({
                                "voice": c.voice,
                                "rate": c.rate,
                                "pitch": c.pitch,
                                "volume_pct": c.volume_pct
                            })
                        });
                    let combined = json!({
                        "device_id": dev_id,
                        "music": music_state,
                        "tts": tts_cfg,
                    });
                    json!({
                        "contents": [{
                            "uri": uri,
                            "mimeType": res_spec.mime_type,
                            "text": combined.to_string()
                        }]
                    })
                }
                "desktop" | "windows" | "processes" | "clipboard" => {
                    let advertised = load_device_advertised_resources(main, dev_id).await;
                    let supported = advertised
                        .iter()
                        .any(|u| u.ends_with(&format!("/{}", res_spec.suffix)));
                    if !supported || state.hub.get_peer(dev_id).is_none() {
                        return error(
                            -32002,
                            "目标设备当前离线或未授权上报该实时资源，已拒绝读取。",
                        );
                    }
                    let (tool_name, tool_args) = match res_spec.suffix {
                        "desktop" => (gh_protocol::TOOL_OBSERVE, json!({})),
                        "windows" => (gh_protocol::TOOL_WINDOWS, json!({})),
                        "processes" => (gh_protocol::TOOL_PROCESSES, json!({})),
                        "clipboard" => (gh_protocol::TOOL_CLIPBOARD, json!({ "action": "get" })),
                        _ => return error(-32002, "资源不可用。"),
                    };
                    let mcp_res = match dispatch_device_mcp_tool(
                        state, dev_id, tool_name, tool_args, false, 20,
                    )
                    .await
                    {
                        Ok(r) => r,
                        Err(msg) => return error(-32002, &msg),
                    };
                    if res_spec.suffix == "desktop" {
                        let blob = extract_desktop_jpeg_blob(state, &mcp_res).await;
                        match blob {
                            Some(b64) => json!({
                                "contents": [{
                                    "uri": uri,
                                    "mimeType": "image/jpeg",
                                    "blob": b64
                                }]
                            }),
                            None => return error(-32002, "节点未返回有效的桌面截图数据。"),
                        }
                    } else if res_spec.suffix == "clipboard" {
                        let parsed: Value = mcp_res
                            .data
                            .as_deref()
                            .and_then(|r| serde_json::from_str(r.get()).ok())
                            .unwrap_or_else(|| json!({}));
                        let text = parsed
                            .get("text")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        json!({
                            "contents": [{
                                "uri": uri,
                                "mimeType": "text/plain",
                                "text": text
                            }]
                        })
                    } else {
                        let text = mcp_res
                            .data
                            .as_deref()
                            .map(|r| r.get().to_owned())
                            .unwrap_or_else(|| "{}".into());
                        json!({
                            "contents": [{
                                "uri": uri,
                                "mimeType": "application/json",
                                "text": text
                            }]
                        })
                    }
                }
                _ => return error(-32002, "资源不可用。"),
            }
        }
        "tools/call" => {
            let empty = json!({});
            let Some(args) = params.get("arguments").unwrap_or(&empty).as_object() else {
                return error(-32602, "工具参数须为对象。");
            };
            let Ok(list) = devices(main).await else {
                return error(-32603, "读取设备列表失败。");
            };
            let tool_name = params["name"].as_str().unwrap_or_default();
            let Some(spec) = gh_protocol::find_canonical_tool_by_external(tool_name) else {
                return error(-32602, "未知工具。");
            };
            match spec.external_name {
                "devices_list" if args.is_empty() => tool_result(json!({ "devices": list })),
                "devices_list" => tool_error("devices_list 不接受参数。"),
                "ssh_connect" | "ssh_disconnect" => {
                    let target = args
                        .get("device_id")
                        .map_or(Some(device), Value::as_str)
                        .unwrap_or_default();
                    let Some(d) = find(&list, target) else {
                        return Some(json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": tool_error("请指定有效的 SSH 受管设备 ID 或唯一名称。")
                        }));
                    };
                    if !device.is_empty() && find(&list, device) != Some(d) {
                        return Some(json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": tool_error("目标设备与当前已绑定设备不符。")
                        }));
                    }
                    if d["ssh_managed"] != true {
                        tool_error("目标设备不是 SSH 受管设备。")
                    } else {
                        let dev_id = d["id"].as_str().unwrap_or_default().to_owned();
                        if spec.external_name == "ssh_disconnect" {
                            let _ = crate::fleet::disconnect_ssh_session(state, &dev_id, user).await;
                            tool_result(json!({
                                "device_id": dev_id,
                                "conn_state": "offline",
                                "disconnected": true
                            }))
                        } else {
                            match crate::fleet::reconnect_ssh_device(state, &dev_id, user).await {
                                Ok(outcome) => tool_result(
                                    serde_json::to_value(outcome).unwrap_or_else(|_| json!({ "ok": true })),
                                ),
                                Err(err) => tool_error(&err.to_string()),
                            }
                        }
                    }
                }
                "device_get_status" => {
                    let target = args
                        .get("device_id")
                        .map_or(Some(device), Value::as_str)
                        .unwrap_or_default();
                    let allowed_keys = args
                        .keys()
                        .all(|k| matches!(k.as_str(), "device_id" | "include_disks" | "include_network"));
                    match find(&list, target) {
                        Some(d)
                            if allowed_keys
                                && (device.is_empty() || find(&list, device) == Some(d)) =>
                        {
                            let mut out = d.clone();
                            if let Some(obj) = out.as_object_mut() {
                                let dev_id = d["id"].as_str().unwrap_or_default();
                                obj.insert(
                                    "source".into(),
                                    json!(if state.hub.get_peer(dev_id).is_some() {
                                        "connected_snapshot"
                                    } else {
                                        "last_reported_snapshot"
                                    }),
                                );
                            }
                            tool_result(out)
                        }
                        _ => tool_error("请指定有效的设备 ID 或唯一名称，且不得传入未知参数。"),
                    }
                }
                name @ ("music_search" | "music_play" | "music_control" | "music_download"
                | "tts_speak" | "tts_control" | "tts_voices") => {
                    let mut args = args.clone();
                    let target = args.remove("device_id").unwrap_or_else(|| json!(device));
                    match find(&list, target.as_str().unwrap_or_default()) {
                        Some(d) if device.is_empty() || find(&list, device) == Some(d) => {
                            audio_call(state, user, d, name, Value::Object(args)).await
                        }
                        _ => tool_error("请指定有效的设备 ID 或唯一名称。"),
                    }
                }
                "browser_eval" => {
                    tool_error("browser_eval 默认拒绝执行未通过独立安全策略评审的任意脚本。")
                }
                _ => {
                    let mut args_map = args.clone();
                    let target = args_map.remove("device_id").unwrap_or_else(|| json!(device));
                    let Some(d) = find(&list, target.as_str().unwrap_or_default()) else {
                        return Some(json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": tool_error("请指定有效的设备 ID 或唯一名称。")
                        }));
                    };
                    if !device.is_empty() && find(&list, device) != Some(d) {
                        return Some(json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": tool_error("目标设备与当前已绑定设备不符。")
                        }));
                    }
                    let dev_id = d["id"].as_str().unwrap_or_default();
                    let approved =
                        d["auto_approve"] == true && d["platform"].as_str() != Some("android");
                    if spec.risk_level == "high_risk" && !approved {
                        tool_error(&format!(
                            "工具 {} 属于高风险操作，当前设备未开启自动审批（且 Android 禁止自动审批），已拒绝执行。",
                            spec.external_name
                        ))
                    } else {
                        match dispatch_device_mcp_tool(
                            state,
                            dev_id,
                            spec.internal_name,
                            Value::Object(args_map),
                            approved,
                            30,
                        )
                        .await
                        {
                            Ok(res) => {
                                let payload: Value = res
                                    .data
                                    .as_deref()
                                    .and_then(|r| serde_json::from_str(r.get()).ok())
                                    .unwrap_or_else(|| json!({ "ok": true }));
                                tool_result(payload)
                            }
                            Err(msg) => tool_error(&msg),
                        }
                    }
                }
            }
        }
        _ => return error(-32601, "Method not found"),
    };
    Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
}

/// 读取设备最近上报的 `mcp_resources` URI 列表。
async fn load_device_advertised_resources(main: &SqliteStore, device_id: &str) -> Vec<String> {
    let dev = device_id.to_owned();
    let raw: Option<String> = main
        .read(move |conn| {
            use rusqlite::OptionalExtension;
            conn.query_row(
                "SELECT COALESCE(mcp_resources, '[]') FROM devices WHERE id = ?1",
                [dev],
                |r| r.get(0),
            )
            .optional()
        })
        .await
        .ok()
        .flatten();
    raw.and_then(|s| serde_json::from_str::<Vec<Value>>(&s).ok())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|v| v.get("uri").and_then(|u| u.as_str()).map(str::to_owned))
        .collect()
}

/// 读取设备最近上报的 `mcp_tools` 内部工具名列表。
pub(crate) async fn load_device_advertised_tools(main: &SqliteStore, device_id: &str) -> Vec<String> {
    let dev = device_id.to_owned();
    let raw: Option<String> = main
        .read(move |conn| {
            use rusqlite::OptionalExtension;
            conn.query_row(
                "SELECT COALESCE(mcp_tools, '[]') FROM devices WHERE id = ?1",
                [dev],
                |r| r.get(0),
            )
            .optional()
        })
        .await
        .ok()
        .flatten();
    raw.and_then(|s| serde_json::from_str::<Vec<Value>>(&s).ok())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|v| v.get("name").and_then(|u| u.as_str()).map(str::to_owned))
        .collect()
}

/// 向在线目标设备（含宿主节点代理的 SSH 受管设备）下发一次性工具调用并等待真实 `MCPResult`（绝不写入 `chat_messages`）。
pub(crate) async fn dispatch_device_mcp_tool(
    state: &AppState,
    device_id: &str,
    internal_name: &str,
    args: Value,
    approved: bool,
    timeout_sec: u64,
) -> Result<gh_protocol::MCPResult, String> {
    // 若目标设备为通过宿主节点代理的活跃 SSH 会话，经宿主节点下发 `ssh.mcp_call` 并由 `SshMcpResult` 回传（Doc 08 §3）。
    if let Some(ssh_rec) = state.ssh_sessions.get(device_id) {
        if let crate::fleet::SshTransportMode::HostAgent { host_agent_id } = ssh_rec.mode {
            let Some(host_peer) = state.hub.get_peer(&host_agent_id) else {
                return Err("目标 SSH 设备的托管宿主节点当前离线。".into());
            };
            let task_id = crate::workbench::reports::new_task_id();
            let call_id = gh_protocol::new_id();
            let rx = host_peer
                .register_mcp_pending(call_id.clone())
                .await
                .map_err(str::to_owned)?;
            let raw_args = serde_json::value::to_raw_value(&args)
                .map_err(|e| format!("序列化工具参数失败：{e}"))?;
            let payload = gh_protocol::SshMcpCallPayload {
                call_id: call_id.clone(),
                target_device_id: device_id.to_owned(),
                task_id,
                generation: ssh_rec.generation,
                tool_name: internal_name.to_owned(),
                arguments: raw_args,
                approved,
            };
            if let Err(err) = host_peer
                .send_zero_seq(gh_protocol::MessageType::SshMcpCall, &payload)
                .await
            {
                host_peer.remove_mcp_pending(&call_id).await;
                return Err(format!("向宿主节点下发 SSH 工具调用失败：{err}"));
            }
            let waited = tokio::time::timeout(std::time::Duration::from_secs(timeout_sec), rx).await;
            host_peer.remove_mcp_pending(&call_id).await;
            let res = match waited {
                Ok(Ok(r)) => r,
                Ok(Err(_)) => return Err("宿主节点在 SSH 工具执行期间断开连接。".into()),
                Err(_) => return Err(format!("等待 SSH 工具 {} 执行超时。", internal_name)),
            };
            if !res.error.is_empty() {
                return Err(format_mcp_error_code(&res.error));
            }
            return Ok(res);
        }
    }

    let Some(peer) = state.hub.get_peer(device_id) else {
        return Err("目标设备当前离线，无法执行该工具。".into());
    };
    let advertised = load_device_advertised_tools(&state.stores.main, device_id).await;
    if !advertised.iter().any(|t| t == internal_name) {
        return Err(format!(
            "目标设备未上报或未授权能力 {}，已拒绝调用。",
            internal_name
        ));
    }

    let task_id = crate::workbench::reports::new_task_id();
    let call_id = gh_protocol::new_id();
    let now = gh_protocol::now_unix_ms();
    let expires_at = now + ((timeout_sec + 5) * 1000) as i64;

    let rx = peer
        .register_mcp_pending(call_id.clone())
        .await
        .map_err(str::to_owned)?;

    let assign = gh_protocol::TaskAssignment {
        task_id: task_id.clone(),
        capability: gh_protocol::BRAIN_TASK_CAPABILITY.into(),
        lane: gh_protocol::Lane::Ui,
        title: format!("MCP:{internal_name}"),
        expires_at,
    };
    if let Err(err) = peer
        .send_zero_seq(gh_protocol::MessageType::TaskAssign, &assign)
        .await
    {
        peer.remove_mcp_pending(&call_id).await;
        return Err(format!("向设备下发任务失败：{err}"));
    }

    let raw_args = match serde_json::value::to_raw_value(&args) {
        Ok(raw) => raw,
        Err(e) => {
            peer.remove_mcp_pending(&call_id).await;
            let _ = peer
                .send_zero_seq(
                    gh_protocol::MessageType::McpTaskFinish,
                    &gh_protocol::TaskControl {
                        task_id: task_id.clone(),
                        force: false,
                    },
                )
                .await;
            return Err(format!("序列化工具参数失败：{e}"));
        }
    };
    let call = gh_protocol::MCPCall {
        call_id: call_id.clone(),
        task_id: task_id.clone(),
        tool_name: internal_name.to_owned(),
        arguments: raw_args,
        display: gh_protocol::TaskDisplay {
            task_id: task_id.clone(),
            title: format!("MCP:{internal_name}"),
            step_index: 1,
            step_total: 1,
            step_name: internal_name.to_owned(),
            state: gh_protocol::TaskState::Running,
        },
        approved,
        window_id: String::new(),
    };
    if let Err(err) = peer
        .send_zero_seq(gh_protocol::MessageType::McpToolCall, &call)
        .await
    {
        peer.remove_mcp_pending(&call_id).await;
        let _ = peer
            .send_zero_seq(
                gh_protocol::MessageType::McpTaskFinish,
                &gh_protocol::TaskControl {
                    task_id: task_id.clone(),
                    force: false,
                },
            )
            .await;
        return Err(format!("向设备下发工具调用失败：{err}"));
    }

    let waited = tokio::time::timeout(std::time::Duration::from_secs(timeout_sec), rx).await;
    // 统一在全部退出路径（成功、断连、超时、取消）幂等清理 pending 并释放 Core 侧临时任务槽位（Doc 08 §13）。
    peer.remove_mcp_pending(&call_id).await;
    let _ = peer
        .send_zero_seq(
            gh_protocol::MessageType::McpTaskFinish,
            &gh_protocol::TaskControl {
                task_id,
                force: false,
            },
        )
        .await;

    let res = match waited {
        Ok(Ok(r)) => r,
        Ok(Err(_)) => {
            return Err("目标设备在工具执行期间断开连接。".into());
        }
        Err(_) => {
            return Err(format!("等待设备执行工具 {} 超时。", internal_name));
        }
    };

    if !res.error.is_empty() {
        return Err(format_mcp_error_code(&res.error));
    }
    Ok(res)
}

/// 将 Core 返回的标准工具错误码映射为可读错误提示，明确区分未授权、离线、超时与用户拒绝。
fn format_mcp_error_code(code: &str) -> String {
    match code {
        "E_CAP_UNSUPPORTED" => "目标设备不支持或未启用该能力（E_CAP_UNSUPPORTED）。".into(),
        "E_APPROVAL_REQUIRED" => "该操作需要明确审批授权后方可执行（E_APPROVAL_REQUIRED）。".into(),
        "E_HELPER_UNAVAILABLE" => "目标设备原生 Helper/APK 尚未就绪（E_HELPER_UNAVAILABLE）。".into(),
        "E_BROWSER_BRIDGE_UNAVAILABLE" => {
            "目标设备浏览器扩展桥接尚未就绪（E_BROWSER_BRIDGE_UNAVAILABLE）。".into()
        }
        "E_CANCELLED" => "操作已被取消或用户拒绝（E_CANCELLED）。".into(),
        "E_TIMEOUT" => "设备执行该工具超时（E_TIMEOUT）。".into(),
        "E_BUSY" => "目标设备当前并发任务已满，请稍后重试（E_BUSY）。".into(),
        other => format!("设备工具执行失败：{other}"),
    }
}

/// 从 `screen.observe` 返回的 `MCPResult` 中提取 Base64 JPEG 截图载荷（支持内联字段或附件读取）。
async fn extract_desktop_jpeg_blob(state: &AppState, res: &gh_protocol::MCPResult) -> Option<String> {
    if let Some(raw) = res.data.as_deref() {
        if let Ok(val) = serde_json::from_str::<Value>(raw.get()) {
            for key in ["image_base64", "jpeg_base64", "blob", "data"] {
                if let Some(s) = val.get(key).and_then(Value::as_str) {
                    if !s.is_empty() {
                        return Some(s.to_owned());
                    }
                }
            }
        }
    }
    if !res.attachment_id.is_empty() {
        if let Ok(Some(bytes)) =
            crate::workbench::attachments::read(state, &res.attachment_id, false).await
        {
            use base64::Engine as _;
            return Some(base64::engine::general_purpose::STANDARD.encode(&bytes));
        }
    }
    None
}

async fn audio_call(
    state: &AppState,
    user: i64,
    device: &Value,
    name: &str,
    mut args: Value,
) -> Value {
    let id = device["id"].as_str().unwrap_or_default();
    if !matches!(device["platform"].as_str(), Some("windows" | "android"))
        || device["ssh_managed"] == true
    {
        return tool_error("该设备不支持音频功能。");
    }
    let action = name.replace('_', ".");
    let Some(spec) = gh_protocol::find_canonical_tool_by_external(name) else {
        return tool_error("未知音频工具。");
    };
    if args
        .as_object()
        .unwrap()
        .keys()
        .any(|k| spec.base_schema["properties"].get(k).is_none())
        || (!matches!(name, "tts_speak" | "tts_control")
            && gh_music::validate_audio_args(&action, args.to_string().as_bytes()).is_err())
    {
        return tool_error("无效的音频参数。");
    }
    if matches!(name, "tts_speak" | "tts_control") {
        let Some(_peer) = state.hub.get_peer(id).filter(|p| p.tts_ready) else {
            return tool_error("目标设备当前离线或未启用语音朗读能力。");
        };
        match dispatch_device_mcp_tool(state, id, &action, args, false, 30).await {
            Ok(res) => {
                let payload: Value = res
                    .data
                    .as_deref()
                    .and_then(|r| serde_json::from_str(r.get()).ok())
                    .unwrap_or_else(|| json!({ "ok": true }));
                return tool_result(payload);
            }
            Err(msg) => return tool_error(&msg),
        }
    }
    if name == "tts_voices" {
        let locale = args["locale"].as_str().unwrap_or("zh-CN");
        if locale.len() > 24 {
            return tool_error("无效的区域标识。");
        }
        let Ok(cfg) = crate::music::load_effective_tts_config(&state.stores.main, id).await else {
            return tool_error("读取语音配置失败。");
        };
        return tool_result(
            json!({"voice":cfg.voice,"rate":cfg.rate,"pitch":cfg.pitch,"volume_pct":cfg.volume_pct,
            "voices":gh_tts::builtin_voices(locale)}),
        );
    }
    if matches!(name, "music_play" | "music_download") {
        if let Some(keyword) = args.as_object_mut().unwrap().remove("keyword") {
            if args.get("track_id").is_some() {
                return tool_error("请只选用 keyword 或 track_id 之一。");
            }
            let result =
                match music_request(state, user, id, "music.search", json!({"keyword":keyword}))
                    .await
                {
                    Ok(v) => v,
                    Err(e) => return tool_error(&e),
                };
            let Some(first) = result["candidates"][0]["track_id"].as_str() else {
                return tool_error("未找到匹配曲目。");
            };
            args["track_id"] = json!(first);
        }
    }
    match music_request(state, user, id, &action, args).await {
        Ok(v) => tool_result(v),
        Err(e) => tool_error(&e),
    }
}

async fn music_request(
    state: &AppState,
    user: i64,
    device: &str,
    action: &str,
    args: Value,
) -> Result<Value, String> {
    use crate::http::sse::CoreSseEvent;
    use crate::music::MusicRequestError;
    use std::time::Duration;
    let err = |e: MusicRequestError| match e {
        MusicRequestError::Db(_) => "读写音乐请求失败。".to_owned(),
        _ => e.to_string(),
    };
    let peer = state
        .hub
        .get_peer(device)
        .filter(|p| {
            p.music_jobs_v1
                && p.music_engine_ready
                && (action != "music.download" || p.music_download_manage)
        })
        .ok_or_else(|| err(MusicRequestError::DeviceUnavailable))?;
    let service = &state.music_requests;
    let mut events = state.events.subscribe();
    let (dto, new) = service
        .create_or_get_idempotent(
            user,
            device,
            &format!("mcp_{}", gh_protocol::new_id()),
            action,
            &args,
            None,
            Some(peer.conn_gen),
        )
        .await
        .map_err(err)?;
    if new {
        service
            .dispatch(&peer, &dto, args, None)
            .await
            .map_err(err)?;
    }
    let wait = async {
        loop {
            match events.recv().await {
                Ok(CoreSseEvent::MusicRequest {
                    request_id, state, ..
                }) if request_id == dto.request_id
                    && !matches!(state.as_str(), "accepted" | "sent" | "running") => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(_) => return Err("音乐事件流已关闭。".to_owned()),
                _ => continue,
            }
            let row = service
                .get_request(user, device, &dto.request_id)
                .await
                .map_err(err)?;
            match row.state.as_str() {
                "succeeded" => return row.result.ok_or_else(|| "节点未返回有效结果。".into()),
                "accepted" | "sent" | "running" => continue,
                _ => {
                    return Err(row
                        .error_code
                        .unwrap_or_else(|| "执行结果未知，请先检查节点状态。".into()))
                }
            }
        }
    };
    tokio::time::timeout(
        Duration::from_secs(if action == "music.download" { 140 } else { 35 }),
        wait,
    )
    .await
    .unwrap_or_else(|_| Err(format!("等待节点回执超时，请核对请求 {}。", dto.request_id)))
}
