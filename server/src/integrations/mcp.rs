//! Authenticated MCP inventory and status resources. Only expose registered, non-revoked devices.
use crate::agents::inventory::FREE_CHAT_DEVICE_ID;
use crate::agents::outbox::enqueue_outbox_in_tx;
use crate::db::DbError;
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

type RequestKey = (i64, String, String, String);
#[derive(Default)]
pub(crate) struct McpStreams {
    sessions: Mutex<HashMap<String, StreamEntry>>,
    active: std::sync::Mutex<HashMap<RequestKey, Option<tokio::sync::oneshot::Sender<()>>>>,
}

struct InFlight(std::sync::Arc<McpStreams>, RequestKey);
impl Drop for InFlight {
    fn drop(&mut self) {
        self.0
            .active
            .lock()
            .expect("MCP request registry")
            .remove(&self.1);
    }
}

impl McpStreams {
    // Keep the reservation until InFlight drops, even after cancellation.
    fn cancel(&self, matches: impl Fn(&RequestKey) -> bool) {
        let mut active = self.active.lock().expect("MCP request registry");
        for (key, slot) in active.iter_mut() {
            if matches(key) {
                if let Some(tx) = slot.take() {
                    let _ = tx.send(());
                }
            }
        }
    }

    pub async fn subscribe(
        &self,
        user: i64,
        device: String,
    ) -> Option<(String, mpsc::Receiver<String>)> {
        let mut streams = self.sessions.lock().await;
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
        let mut streams = self.sessions.lock().await;
        if streams.get(id).is_some_and(|entry| entry.0 == user) {
            streams.remove(id);
            self.cancel(|k| k.0 == user && k.1 == id);
            true
        } else {
            false
        }
    }

    pub async fn close_user(&self, user: i64) {
        self.sessions
            .lock()
            .await
            .retain(|_, entry| entry.0 != user);
        self.cancel(|k| k.0 == user);
    }

    pub async fn sender(&self, user: i64, id: &str) -> Option<(String, mpsc::Sender<String>)> {
        let streams = self.sessions.lock().await;
        let (owner, target, tx) = streams.get(id)?;
        (*owner == user && !tx.is_closed()).then(|| (target.clone(), tx.clone()))
    }
}

pub(crate) async fn devices(state: &AppState) -> Result<Vec<Value>, DbError> {
    let mut list: Vec<(Value,u64)> = state.stores.main.read(|db|{
        let mut stmt=db.prepare("SELECT d.id,d.name,d.platform,d.arch,d.os_version,d.group_name,d.conn_state,
            d.helper_state,d.desktop_state,CASE WHEN EXISTS (SELECT 1 FROM tasks t WHERE t.device_id=d.id AND t.state='waiting_user')
            THEN 'waiting_user' WHEN EXISTS(SELECT 1 FROM tasks t WHERE t.device_id=d.id AND t.state IN ('running','paused','cancelling'))
            THEN 'running' ELSE 'idle' END,d.battery_pct,d.charging,d.last_seen_at,d.task_protocol>=1,d.auto_approve,
            EXISTS(SELECT 1 FROM device_ssh_credentials s WHERE s.device_id=d.id),
            d.task_protocol>=2 AND d.conn_state IN ('online','unstable') AND CASE WHEN json_valid(d.mcp_tools) THEN json_array_length(d.mcp_tools)>0 ELSE 0 END,d.conn_gen
            FROM devices d JOIN device_credentials c ON c.device_id=d.id
            WHERE d.id<>?1 AND d.is_demo=0 AND c.revoked_at IS NULL
            ORDER BY CASE d.conn_state WHEN 'online' THEN 0 WHEN 'unstable' THEN 1 WHEN 'sleeping' THEN 2 ELSE 3 END,
            d.group_name,d.name,d.id")?;
        let rows=stmt.query_map([FREE_CHAT_DEVICE_ID],|r|Ok((json!({
            "id":r.get::<_,String>(0)?,"name":r.get::<_,String>(1)?,"platform":r.get::<_,String>(2)?,
            "arch":r.get::<_,String>(3)?,"os_version":r.get::<_,String>(4)?,"group":r.get::<_,String>(5)?,
            "conn_state":r.get::<_,String>(6)?,"helper_state":r.get::<_,String>(7)?,"desktop_state":r.get::<_,String>(8)?,
            "task_state":r.get::<_,String>(9)?,"battery_pct":r.get::<_,Option<i32>>(10)?,"charging":r.get::<_,Option<bool>>(11)?,
            "last_seen_at":r.get::<_,i64>(12)?,"task_protocol":r.get::<_,bool>(13)?,"is_demo":false,
            "auto_approve":r.get::<_,bool>(14)?,"ssh_managed":r.get::<_,bool>(15)?,"mcp_ready":r.get::<_,bool>(16)?
        }),r.get(17)?)))?;
        rows.collect()
    }).await?;
    let caps = live_capabilities(state, None).await;
    for (device, generation) in &mut list {
        let cap = caps.iter().find(|c| {
            device["id"] == c.device.as_str()
                && (device["ssh_managed"] == true || c.generation == *generation)
        });
        device["mcp_ready"] = json!(cap.is_some_and(|c| !c.tools.is_empty()));
        device["source"] = json!(if cap.is_some_and(|c| !c.tools.is_empty()) {
            "connected_snapshot"
        } else {
            "last_reported_snapshot"
        });
        device["capability_generation"] = json!(cap.map(|c| c.generation));
        device["capability_updated_at"] = json!(cap.map(|c| c.updated_at).filter(|at| *at > 0));
        device["tools"] = json!(cap
            .map(|c| c
                .tools
                .iter()
                .map(|t| gh_protocol::external_tool_name(&t.name))
                .collect::<Vec<_>>())
            .unwrap_or_default());
    }
    Ok(list.into_iter().map(|(d, _)| d).collect())
}

fn find<'a>(list: &'a [Value], target: &str) -> Option<&'a Value> {
    if target.is_empty() || target.chars().count() > 80 || target.chars().any(char::is_control) {
        return None;
    }
    if let Some(item) = list.iter().find(|d| d["id"] == target) {
        return Some(item);
    }
    let mut matching = list.iter().filter(|d| d["name"] == target);
    let first = matching.next()?;
    matching.next().is_none().then_some(first)
}

pub(crate) async fn device_status(
    state: &AppState,
    user: i64,
    device: &Value,
    args: Value,
) -> Result<Value, String> {
    let id = device["id"].as_str().ok_or("设备不存在。")?;
    gh_protocol::validate_base_tool(gh_protocol::TOOL_STATUS, args.to_string().as_bytes())?;
    let mut result = device.clone();
    result["device_id"] = json!(id);
    if !device["tools"]
        .as_array()
        .is_some_and(|tools| tools.iter().any(|t| t == "device_get_status"))
    {
        return Ok(result);
    }
    let reply = dispatch_device_mcp_tool(
        state,
        user,
        id,
        device["capability_generation"]
            .as_u64()
            .ok_or("设备未就绪。")?,
        gh_protocol::TOOL_STATUS,
        args.clone(),
        false,
        20,
    )
    .await?;
    let mut live = reply
        .data
        .as_deref()
        .and_then(|v| serde_json::from_str::<Value>(v.get()).ok())
        .filter(Value::is_object)
        .ok_or("设备状态回执无效。")?;
    for (flag, key) in [("include_disks", "disks"), ("include_network", "network")] {
        if args[flag] == false {
            if let Some(d) = live["device"].as_object_mut() {
                d.remove(key);
            }
            if let Some(d) = live.as_object_mut() {
                d.remove(key);
            }
        }
    }
    if let Some(map) = live.as_object_mut() {
        if let Some(base) = result.as_object() {
            for (key, v) in base {
                map.entry(key.clone()).or_insert_with(|| v.clone());
            }
        }
    }
    live["device_id"] = json!(id);
    live["id"] = json!(id);
    live["source"] = json!("live");
    live["conn_state"] = device["conn_state"].clone();
    Ok(live)
}

fn tool_result(v: Value) -> Value {
    let v = if v.is_object() { v } else { json!({"data":v}) };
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
    handle_scoped_mcp(state, user, body, device, "").await
}

// Only active IDs are reserved. Clients may reuse an ID after completion.
// Scope reservations by identity, transport session, device binding and JSON ID type.
pub(crate) fn handle_scoped_mcp(
    state: &AppState,
    user: i64,
    body: Value,
    device: &str,
    session: &str,
) -> impl std::future::Future<Output = Option<Value>> + Send + 'static {
    // Register synchronously so a legacy POST cannot acknowledge an untracked call.
    let registry = &state.mcp_streams;
    let key = |id: &Value| (user, session.to_owned(), device.to_owned(), id.to_string());
    let id = body["id"].clone();
    let mut slot = None;
    let mut error = None;
    if body["jsonrpc"] == "2.0"
        && body["method"] == "notifications/cancelled"
        && body.get("id").is_none()
    {
        let request = &body["params"]["requestId"];
        if request.is_string() || request.is_number() {
            let target = key(request);
            registry.cancel(|k| k == &target);
        }
    } else if body.get("id").is_some() && id.is_null() {
        error = Some(json!({"code":-32600,"message":"Invalid request id"}));
    } else if body["jsonrpc"] == "2.0"
        && (id.is_string() || id.is_number())
        && matches!(
            body["method"].as_str(),
            Some("resources/read" | "tools/call")
        )
    {
        let k = key(&id);
        let mut active = registry.active.lock().expect("MCP request registry");
        if active.len() >= 256 || active.contains_key(&k) {
            error = Some(json!({"code":-32000,"message":"请求正在执行或队列已满。"}));
        } else {
            let (tx, rx) = tokio::sync::oneshot::channel();
            active.insert(k.clone(), Some(tx));
            slot = Some((InFlight(registry.clone(), k), rx));
        }
    }
    let state = state.clone();
    let device = device.to_owned();
    async move {
        if let Some(error) = error {
            return Some(json!({"jsonrpc":"2.0","id":id,"error":error}));
        }
        let dispatch = dispatch_jsonrpc(&state, user, body, &device);
        let Some((_guard, rx)) = slot else {
            return dispatch.await;
        };
        tokio::select! {
            biased;
            _=rx=>Some(json!({"jsonrpc":"2.0","id":id,"error":{"code":-32800,"message":"请求已取消，已下发的操作请核对设备状态。"}})),
            result=dispatch=>result,
        }
    }
}

async fn dispatch_jsonrpc(state: &AppState, user: i64, body: Value, device: &str) -> Option<Value> {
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
            let target = if require_device {
                None
            } else {
                let Ok(list) = devices(state).await else {
                    return error(-32603, "读取设备列表失败。");
                };
                let Some(d) = find(&list, device) else {
                    return error(-32002, "设备不可用。");
                };
                Some(d.clone())
            };
            // 不论设备当前是否在线，始终全量暴露项目内全部规范 MCP 工具；
            // 实际调用时再校验目标设备是否在线与能力是否匹配并返回清晰错误。
            let tools: Vec<Value> = gh_protocol::canonical_external_tools()
                .iter()
                .map(|spec| {
                    let mut tool = gh_protocol::build_addressed_tool_json(spec, require_device);
                    if let Some(platform) = target.as_ref().and_then(|d| d["platform"].as_str()) {
                        constrain_schema(platform, spec.internal_name, &mut tool["inputSchema"]);
                    }
                    tool
                })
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
                let Ok(devs) = devices(state).await else {
                    return error(-32603, "读取设备列表失败。");
                };
                if let Some(d) = find(&devs, device) {
                    let dev_id = d["id"].as_str().unwrap_or_default();
                    let live = live_capabilities(state, Some(dev_id)).await;
                    gh_protocol::CANONICAL_DEVICE_RESOURCES
                        .iter()
                        .filter(|res| {
                            res.suffix == "status" || live.iter().any(|c| c.has_resource(res))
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
            let Ok(list) = devices(state).await else {
                return error(-32603, "读取设备列表失败。");
            };
            let Some(dev_obj) = find(&list, &target) else {
                return error(-32002, "资源不可用。");
            };
            if !device.is_empty() && find(&list, device) != Some(dev_obj) {
                return error(-32002, "资源不可用。");
            }
            let dev_id = dev_obj["id"].as_str().unwrap_or_default();
            if res_spec.suffix != "status"
                && !live_capabilities(state, Some(dev_id))
                    .await
                    .iter()
                    .any(|c| c.has_resource(res_spec))
            {
                return error(-32002, "设备离线或未声明该资源及对应工具。");
            }
            match res_spec.suffix {
                "status" => {
                    let mut payload = match device_status(state, user, dev_obj, json!({})).await {
                        Ok(data) => data,
                        Err(msg) => return error(-32002, &msg),
                    };
                    redact_resource(&mut payload);
                    let status_text = payload.to_string();
                    if status_text.len() > gh_protocol::MAX_TOOL_DATA_SIZE {
                        return error(-32002, "实时资源内容过大。");
                    }
                    json!({
                        "contents": [{
                            "uri": uri,
                            "mimeType": res_spec.mime_type,
                            "text": status_text
                        }]
                    })
                }
                "audio" => {
                    if !matches!(dev_obj["platform"].as_str(), Some("windows" | "android"))
                        || dev_obj["ssh_managed"] == true
                    {
                        return error(-32002, "该设备不支持音频与朗读状态资源。");
                    }
                    let status = json!({"action":"status"});
                    let generation = dev_obj["capability_generation"].as_u64();
                    let (music, speech) = tokio::join!(
                        tokio::time::timeout(
                            std::time::Duration::from_secs(5),
                            audio_request(
                                state,
                                user,
                                dev_id,
                                "music.control",
                                status.clone(),
                                None,
                                generation,
                                true
                            )
                        ),
                        tokio::time::timeout(
                            std::time::Duration::from_secs(5),
                            audio_request(
                                state,
                                user,
                                dev_id,
                                "tts.control",
                                status.clone(),
                                None,
                                generation,
                                true
                            )
                        ),
                    );
                    let music_state = music
                        .ok()
                        .and_then(Result::ok)
                        .map(|value| public_playback_status(&value))
                        .unwrap_or_else(|| json!({"available":false}));
                    let speech_state = speech
                        .ok()
                        .and_then(Result::ok)
                        .unwrap_or_else(|| json!({"available":false}));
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
                    let mut tts = tts_cfg.clone().unwrap_or_else(|| json!({}));
                    if let (Some(dst), Some(src)) = (tts.as_object_mut(), speech_state.as_object())
                    {
                        dst.extend(src.clone());
                    }
                    let combined = json!({"device_id":dev_id,"music":music_state,"tts":tts,
                        "speech":speech_state,"tts_config":tts_cfg});
                    json!({
                        "contents": [{
                            "uri": uri,
                            "mimeType": res_spec.mime_type,
                            "text": combined.to_string()
                        }]
                    })
                }
                "desktop" | "windows" | "processes" | "clipboard" => {
                    let (tool_name, tool_args) = match res_spec.suffix {
                        "desktop" => (gh_protocol::TOOL_OBSERVE, json!({})),
                        "windows" => (gh_protocol::TOOL_WINDOWS, json!({})),
                        "processes" => (gh_protocol::TOOL_PROCESSES, json!({})),
                        "clipboard" => (gh_protocol::TOOL_CLIPBOARD, json!({ "action": "get" })),
                        _ => return error(-32002, "资源不可用。"),
                    };
                    let approved = match super::mcp_approval::authorize(
                        state, user, dev_obj, tool_name, &tool_args,
                    )
                    .await
                    {
                        Ok(value) => value,
                        Err(e) => return error(-32002, &e),
                    };
                    let Some(generation) = dev_obj["capability_generation"].as_u64() else {
                        return error(-32002, "设备已离线。");
                    };
                    let deadline = if res_spec.suffix == "desktop" { 75 } else { 15 };
                    let mcp_res = match tokio::time::timeout(
                        std::time::Duration::from_secs(deadline + 2),
                        dispatch_device_mcp_tool(
                            state, user, dev_id, generation, tool_name, tool_args, approved,
                            deadline,
                        ),
                    )
                    .await
                    {
                        Ok(Ok(r)) => r,
                        Ok(Err(msg)) => return error(-32002, &msg),
                        Err(_) => return error(-32002, "实时资源读取超时。"),
                    };
                    let max = if res_spec.suffix == "desktop" {
                        4 * gh_protocol::MAX_SCREENSHOT_SIZE.div_ceil(3) + 4096
                    } else {
                        256 << 10
                    };
                    if mcp_res.data.as_ref().is_some_and(|r| r.get().len() > max) {
                        return error(-32002, "实时资源内容过大。");
                    }
                    if res_spec.suffix == "desktop" {
                        let blob = tokio::time::timeout(
                            std::time::Duration::from_secs(5),
                            extract_desktop_jpeg_blob(state, dev_id, &mcp_res),
                        )
                        .await
                        .ok()
                        .flatten();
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
                        let Some(text) = parsed.get("text").and_then(Value::as_str) else {
                            return error(-32002, "设备未返回有效的剪贴板数据。");
                        };
                        json!({
                            "contents": [{
                                "uri": uri,
                                "mimeType": "text/plain",
                                "text": text
                            }]
                        })
                    } else {
                        let Some(mut resource) = mcp_res
                            .data
                            .as_deref()
                            .and_then(|r| serde_json::from_str::<Value>(r.get()).ok())
                        else {
                            return error(-32002, "设备未返回有效资源。");
                        };
                        redact_resource(&mut resource);
                        let text = resource.to_string();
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
            let Ok(list) = devices(state).await else {
                return error(-32603, "读取设备列表失败。");
            };
            let mut normalized = args.clone();
            if !device.is_empty()
                && normalized
                    .get("device_id")
                    .is_some_and(|v| v.is_null() || v.as_str().is_some_and(|s| s.trim().is_empty()))
            {
                normalized.remove("device_id");
            }
            let args = &normalized;
            let tool_name = params["name"].as_str().unwrap_or_default();
            let Some(spec) = gh_protocol::find_canonical_tool_by_external(tool_name) else {
                return error(-32602, "未知工具。");
            };
            match spec.external_name {
                "devices_list" if args.is_empty() => tool_result(json!({ "devices": list })),
                "devices_list" => tool_error("devices_list 不接受参数。"),
                "ssh_connect" | "ssh_disconnect" => {
                    if args.keys().any(|k| k != "device_id") {
                        return Some(
                            json!({"jsonrpc":"2.0","id":id,"result":tool_error("SSH 连接工具仅接受 device_id。")}),
                        );
                    }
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
                            match crate::fleet::ssh_session::disconnect_ssh_session_report(
                                state, &dev_id, user,
                            )
                            .await
                            {
                                Ok((false, _)) => tool_error("SSH 设备凭据已失效。"),
                                Ok((true, Some(false))) => tool_error(
                                    "控制器已断开 SSH 会话，未能通知中转节点，请核实远端终端状态。",
                                ),
                                Ok((true, queued)) => {
                                    tool_result(json!({"device_id":dev_id,"conn_state":"offline",
                                    "disconnected":true,"changed":true,"relay_disconnect_queued":queued}))
                                }
                                Err(err) => tool_error(&err.to_string()),
                            }
                        } else {
                            match crate::fleet::ssh_session::ensure_ssh_device(state, &dev_id, user).await {
                                Ok(outcome) => {
                                    let connected =
                                        outcome.phase == "ready" && outcome.conn_state == "online";
                                    let mut result = json!(outcome);
                                    result["connected"] = json!(connected);
                                    tool_result(result)
                                }
                                Err(err) => tool_error(&err.to_string()),
                            }
                        }
                    }
                }
                "desktop_rdp" => {
                    let mut args_map = args.clone();
                    let target = args_map
                        .remove("device_id")
                        .unwrap_or_else(|| json!(device));
                    let Some(d) = find(&list, target.as_str().unwrap_or_default()) else {
                        return Some(json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": tool_error("请指定有效的 Windows 设备 ID 或唯一名称。")
                        }));
                    };
                    if !device.is_empty() && find(&list, device) != Some(d) {
                        return Some(json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": tool_error("目标设备与当前已绑定设备不符。")
                        }));
                    }
                    if d["platform"] != "windows" || d["ssh_managed"] == true {
                        tool_error("desktop_rdp 仅支持 Windows Agent 设备。")
                    } else if state
                        .hub
                        .get_peer(d["id"].as_str().unwrap_or_default())
                        .is_none()
                    {
                        tool_error("目标设备当前离线，无法执行 RDP 操作。")
                    } else {
                        let clean_args = Value::Object(args_map);
                        if let Err(err) = gh_protocol::validate_base_tool(
                            gh_protocol::TOOL_DESKTOP_RDP,
                            clean_args.to_string().as_bytes(),
                        ) {
                            tool_error(&err)
                        } else {
                            match super::mcp_approval::authorize_server_tool(
                                state,
                                user,
                                d,
                                gh_protocol::TOOL_DESKTOP_RDP,
                                &clean_args,
                            )
                            .await
                            {
                                Err(e) => tool_error(&e),
                                Ok(_) => {
                                    let kind = match clean_args["action"].as_str() {
                                        Some("preflight") => gh_protocol::MessageType::RdpPreflight,
                                        Some("unlock") => gh_protocol::MessageType::RdpUnlock,
                                        Some("lock") => gh_protocol::MessageType::RdpLock,
                                        _ => {
                                            return Some(json!({
                                                "jsonrpc": "2.0",
                                                "id": id,
                                                "result": tool_error("无效的 RDP 操作类型。")
                                            }));
                                        }
                                    };
                                    let dev_id = d["id"].as_str().unwrap_or_default();
                                    match crate::agents::dispatch_rdp_operation(
                                        state, dev_id, kind, user,
                                    )
                                    .await
                                    {
                                        Ok(mut out) => {
                                            if let Some(obj) = out.as_object_mut() {
                                                obj.insert("device_id".into(), json!(dev_id));
                                            }
                                            tool_result(out)
                                        }
                                        Err(err) => tool_error(&err.message),
                                    }
                                }
                            }
                        }
                    }
                }
                "probe_metrics" => {
                    let mut args_map = args.clone();
                    let target = args_map
                        .remove("device_id")
                        .unwrap_or_else(|| json!(device));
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
                    let clean_args = Value::Object(args_map);
                    if let Err(err) = gh_protocol::validate_base_tool(
                        gh_protocol::TOOL_PROBE_METRICS,
                        clean_args.to_string().as_bytes(),
                    ) {
                        tool_error(&err)
                    } else {
                        let dev_id = d["id"].as_str().unwrap_or_default();
                        match crate::probe::check_probe_access(&state.stores.main, dev_id, false)
                            .await
                        {
                            Err(err) => tool_error(&err.to_string()),
                            Ok(auth_dev) => {
                                let action = clean_args["action"].as_str().unwrap_or("overview");
                                let now = gh_protocol::now_unix_ms();
                                let to = clean_args["to"].as_i64().unwrap_or(now);
                                let from = clean_args["from"]
                                    .as_i64()
                                    .unwrap_or_else(|| to.saturating_sub(3_600_000).max(0));
                                let step = clean_args["step"].as_str().unwrap_or("auto");
                                match action {
                                    "overview" => {
                                        match crate::probe::build_device_probe_detail(
                                            &state.stores.main,
                                            &state.probe_runtime,
                                            &state.probe_windows,
                                            &auth_dev,
                                            state.probe_host_cache.latest_snapshot(dev_id),
                                        )
                                        .await
                                        {
                                            Ok(detail) => tool_result(
                                                serde_json::to_value(detail).unwrap_or_default(),
                                            ),
                                            Err(err) => tool_error(&err.to_string()),
                                        }
                                    }
                                    "host_history" => match state.stores.metrics_store() {
                                        Err(err) => tool_error(&err.to_string()),
                                        Ok(metrics) => {
                                            if from < 0 || to <= from {
                                                tool_error("历史查询需要 0 <= from < to。")
                                            } else {
                                                match crate::probe::query_host_history(
                                                    metrics, dev_id, from, to, step,
                                                )
                                                .await
                                                {
                                                    Ok(history) => tool_result(
                                                        serde_json::to_value(history)
                                                            .unwrap_or_default(),
                                                    ),
                                                    Err(err) => tool_error(&err.to_string()),
                                                }
                                            }
                                        }
                                    },
                                    "tcping_series" => match state.stores.metrics_store() {
                                        Err(err) => tool_error(&err.to_string()),
                                        Ok(metrics) => {
                                            if from < 0 || to <= from {
                                                tool_error("历史查询需要 0 <= from < to。")
                                            } else {
                                                match crate::probe::query_device_tcping_series(
                                                    &state.stores.main,
                                                    metrics,
                                                    dev_id,
                                                    from,
                                                    to,
                                                    step,
                                                )
                                                .await
                                                {
                                                    Ok(series) => tool_result(
                                                        serde_json::to_value(series)
                                                            .unwrap_or_default(),
                                                    ),
                                                    Err(err) => tool_error(&err.to_string()),
                                                }
                                            }
                                        }
                                    },
                                    _ => tool_error("不支持的探针查询动作。"),
                                }
                            }
                        }
                    }
                }
                "device_ops" => {
                    let mut args_map = args.clone();
                    let target = args_map
                        .remove("device_id")
                        .unwrap_or_else(|| json!(device));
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
                    if d["ssh_managed"] == true {
                        tool_error("device_ops 仅支持 Agent 接入设备。")
                    } else {
                        let clean_args = Value::Object(args_map);
                        if let Err(err) = gh_protocol::validate_base_tool(
                            gh_protocol::TOOL_DEVICE_OPS,
                            clean_args.to_string().as_bytes(),
                        ) {
                            tool_error(&err)
                        } else if clean_args["action"].as_str() != Some("history")
                            && state
                                .hub
                                .get_peer(d["id"].as_str().unwrap_or_default())
                                .is_none()
                        {
                            tool_error("目标设备当前离线，无法执行该运维操作。")
                        } else {
                            match super::mcp_approval::authorize_server_tool(
                                state,
                                user,
                                d,
                                gh_protocol::TOOL_DEVICE_OPS,
                                &clean_args,
                            )
                            .await
                            {
                                Err(e) => tool_error(&e),
                                Ok(_) => {
                                    let dev_id = d["id"].as_str().unwrap_or_default();
                                    let action = clean_args["action"].as_str().unwrap_or("");
                                    if action == "history" {
                                        match crate::agents::get_connection_history(
                                            &state.stores.main,
                                            dev_id,
                                        )
                                        .await
                                        {
                                            Ok(hist) => {
                                                let mut val =
                                                    serde_json::to_value(hist).unwrap_or_default();
                                                if let Some(obj) = val.as_object_mut() {
                                                    obj.insert("device_id".into(), json!(dev_id));
                                                }
                                                tool_result(val)
                                            }
                                            Err(err) => tool_error(&err.to_string()),
                                        }
                                    } else {
                                        let (kind, hours) = match action {
                                            "collect_logs" => (
                                                "log.collect",
                                                clean_args["hours"].as_i64().unwrap_or(24) as i32,
                                            ),
                                            "restart_helper" => ("helper.restart", 0),
                                            "restart_agent" => ("agent.restart", 0),
                                            "reboot" => ("device.reboot", 0),
                                            "wake" => ("device.wake", 0),
                                            "screen_off" => ("device.screen_off", 0),
                                            _ => {
                                                return Some(json!({
                                                    "jsonrpc": "2.0",
                                                    "id": id,
                                                    "result": tool_error("不支持的设备运维操作。")
                                                }));
                                            }
                                        };
                                        match crate::agents::queue_operation(
                                            &state.stores.main,
                                            &state.agent_keys,
                                            dev_id,
                                            user,
                                            kind,
                                            hours,
                                        )
                                        .await
                                        {
                                            Ok(op_id) => {
                                                state.hub.wake_outbox(dev_id);
                                                state.events.device_changed(dev_id.to_owned());
                                                tool_result(json!({
                                                    "device_id": dev_id,
                                                    "operation_id": op_id,
                                                    "kind": kind,
                                                    "state": "queued"
                                                }))
                                            }
                                            Err(err) => tool_error(&err.to_string()),
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                "device_get_status" => {
                    let target = args
                        .get("device_id")
                        .map_or(Some(device), Value::as_str)
                        .unwrap_or_default();
                    let allowed_keys = args.keys().all(|k| {
                        k == "device_id"
                            || (matches!(k.as_str(), "include_disks" | "include_network")
                                && args[k].is_boolean())
                    });
                    match find(&list, target) {
                        Some(d)
                            if allowed_keys
                                && (device.is_empty() || find(&list, device) == Some(d)) =>
                        {
                            let mut options = args.clone();
                            options.remove("device_id");
                            match device_status(state, user, d, Value::Object(options)).await {
                                Ok(v) => tool_result(v),
                                Err(msg) => tool_error(&msg),
                            }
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
                _ => {
                    let mut args_map = args.clone();
                    let target = args_map
                        .remove("device_id")
                        .unwrap_or_else(|| json!(device));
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
                    let args = Value::Object(args_map);
                    let raw = args.to_string();
                    let capture = is_capture(spec.internal_name, &args);
                    if let Err(err) =
                        gh_protocol::validate_base_tool(spec.internal_name, raw.as_bytes())
                    {
                        tool_error(&err)
                    } else if let Some(generation) = d["capability_generation"].as_u64() {
                        let approved = match super::mcp_approval::authorize(
                            state,
                            user,
                            d,
                            spec.internal_name,
                            &args,
                        )
                        .await
                        {
                            Ok(ok) => ok,
                            Err(e) => {
                                return Some(
                                    json!({"jsonrpc":"2.0","id":id,"result":tool_error(&e)}),
                                )
                            }
                        };
                        match dispatch_device_mcp_tool(
                            state,
                            user,
                            dev_id,
                            generation,
                            spec.internal_name,
                            args,
                            approved,
                            gh_protocol::tool_timeout_secs(spec.internal_name, raw.as_bytes()) * 2
                                + 55,
                        )
                        .await
                        {
                            Ok(res) => {
                                // Go `read`：浏览器工具的非对象结果统一包装为 `{"data": ...}`。
                                let raw_data = res
                                    .data
                                    .as_deref()
                                    .map(|r| r.get().trim().to_owned())
                                    .unwrap_or_default();
                                let payload: Value =
                                    if gh_protocol::is_browser_tool(spec.internal_name)
                                        && !raw_data.starts_with('{')
                                    {
                                        let inner: Value =
                                            serde_json::from_str(&raw_data).unwrap_or(Value::Null);
                                        json!({ "data": inner })
                                    } else {
                                        serde_json::from_str(&raw_data).unwrap_or_else(
                                            |_| json!({ "attachment_id": res.attachment_id }),
                                        )
                                    };
                                // Go `read`：observe 或带附件的结果（浏览器截图）附加 image content。
                                if capture {
                                    match extract_desktop_jpeg_blob(state, dev_id, &res).await {
                                        Some(b64) => {
                                            let mut metadata = payload;
                                            if let Some(obj) = metadata.as_object_mut() {
                                                for k in
                                                    ["jpeg", "image_base64", "jpeg_base64", "blob"]
                                                {
                                                    obj.remove(k);
                                                }
                                                if obj.get("data").is_some_and(Value::is_string) {
                                                    obj.remove("data");
                                                }
                                                if !res.attachment_id.is_empty() {
                                                    obj.insert(
                                                        "attachment_id".into(),
                                                        json!(res.attachment_id),
                                                    );
                                                }
                                            }
                                            let mut out = tool_result(metadata);
                                            if let Some(content) =
                                                out.get_mut("content").and_then(Value::as_array_mut)
                                            {
                                                content.push(json!({
                                                    "type": "image",
                                                    "data": b64,
                                                    "mimeType": "image/jpeg"
                                                }));
                                            }
                                            out
                                        }
                                        None => tool_error("设备截图不可用。"),
                                    }
                                } else {
                                    let mut output = tool_result(payload);
                                    if crate::workbench::reports::tool_result_status(&res).0
                                        != "succeeded"
                                    {
                                        output["isError"] = json!(true);
                                    }
                                    output
                                }
                            }
                            Err(msg) => tool_error(&msg),
                        }
                    } else {
                        tool_error("目标设备当前离线或尚未上报能力。")
                    }
                }
            }
        }
        _ => return error(-32601, "Method not found"),
    };
    Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
}

fn constrain_schema(platform: &str, name: &str, schema: &mut Value) {
    let p = &mut schema["properties"];
    if name == gh_protocol::TOOL_SHELL_EXEC {
        if platform != "windows" {
            if let Some(map) = p.as_object_mut() {
                map.remove("run_as");
            }
        }
        p["shell"]["enum"] = match platform {
            "windows" => json!(["powershell", "pwsh", "cmd"]),
            "android" => json!(["sh"]),
            _ => json!(["sh", "ash", "bash"]),
        };
    } else if name == gh_protocol::TOOL_SCRIPT_RUN {
        p["interpreter"]["enum"] = match platform {
            "windows" => json!(["powershell", "pwsh", "cmd", "python", "python3", "auto"]),
            _ => json!(["sh", "ash", "bash", "python", "python3", "auto"]),
        };
    }
    if platform != "android" {
        return;
    }
    match name {
        gh_protocol::TOOL_INPUT => {
            p["mode"]["enum"] = json!(["auto", "paste"]);
        }
        gh_protocol::TOOL_KEY => {
            p["keys"]["maxItems"] = json!(1);
            p["keys"]["items"]["enum"] = json!([
                "back",
                "escape",
                "home",
                "recents",
                "appswitch",
                "notifications",
                "quicksettings"
            ]);
        }
        gh_protocol::TOOL_CLICK => {
            p["button"]["enum"] = json!(["left", "right"]);
            p["hover_only"]["enum"] = json!([false]);
            p["modifiers"]["maxItems"] = json!(0);
        }
        gh_protocol::TOOL_LAUNCH => {
            p["run_as_admin"]["enum"] = json!([false]);
            p["cwd"]["maxLength"] = json!(0);
        }
        gh_protocol::TOOL_OBSERVE => {
            p["annotate"]["enum"] = json!([false]);
            p["window_only"]["enum"] = json!([false]);
            p["monitor"]["maximum"] = json!(0);
            p["window_id"]["maxLength"] = json!(0);
        }
        _ => {}
    }
}

/// Only current, authenticated connections can contribute native capabilities.
pub(crate) struct LiveCapabilities {
    pub(crate) device: String,
    generation: u64,
    updated_at: i64,
    pub(crate) tools: Vec<gh_protocol::MCPTool>,
    resources: Vec<gh_protocol::MCPResource>,
}

impl LiveCapabilities {
    fn supports(&self, name: &str) -> bool {
        self.tools.iter().any(|tool| tool.name == name)
    }

    fn has_resource(&self, res: &gh_protocol::CanonicalResourceSpec) -> bool {
        (self.supports(res.backing_tool)
            || (res.suffix == "audio" && self.supports(gh_protocol::TOOL_TTS_CONTROL)))
            && self.resources.iter().any(|r| {
                r.uri == format!("ghosthand://device/{}", res.suffix)
                    && r.mime_type == res.mime_type
            })
    }
}

pub(crate) async fn live_capabilities(
    state: &AppState,
    target: Option<&str>,
) -> Vec<LiveCapabilities> {
    let single_target = target.is_some();
    let target = target.map(str::to_owned);
    let rows=state.stores.main.read(move|db|{
        let mut stmt=db.prepare("SELECT d.id,d.conn_gen,d.task_protocol,d.mcp_tools,d.mcp_resources,d.platform
            FROM devices d JOIN device_credentials c ON c.device_id=d.id
            WHERE (?1 IS NULL OR d.id=?1) AND d.id<>'__chat__' AND d.is_demo=0 AND c.revoked_at IS NULL
            AND d.conn_state IN ('online','unstable') ORDER BY d.id")?;
        let rows=stmt.query_map([target],|r|Ok((r.get::<_,String>(0)?,r.get::<_,u64>(1)?,
            r.get::<_,i64>(2)?,r.get::<_,String>(3)?,r.get::<_,String>(4)?,r.get::<_,String>(5)?)))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
    }).await.unwrap_or_default();
    let specs = gh_protocol::canonical_external_tools();
    const SSH_TOOL_NAMES: &[&str] = &[
        gh_protocol::TOOL_STATUS,
        gh_protocol::TOOL_FS_LIST,
        gh_protocol::TOOL_FS_READ,
        gh_protocol::TOOL_FS_WRITE,
        gh_protocol::TOOL_FS_MANAGE,
        gh_protocol::TOOL_SHELL_EXEC,
        gh_protocol::TOOL_SCRIPT_RUN,
        gh_protocol::TOOL_PROCESSES,
        gh_protocol::TOOL_PROCESS_MANAGE,
    ];
    rows.into_iter()
        .filter_map(|(id, generation, protocol, raw, res, platform)| {
            if let Some(peer) = state.hub.get_peer(&id).filter(|p| p.conn_gen == generation) {
                let reported: Vec<gh_protocol::MCPTool> = serde_json::from_str(&raw).ok()?;
                let mut tools = Vec::new();
                for spec in &specs {
                    if spec.origin == gh_protocol::CanonicalToolOrigin::Server
                        || !reported.iter().any(|t| t.name == spec.internal_name)
                    {
                        continue;
                    }
                    if protocol < 2
                        && !(gh_protocol::is_audio_tool_name(spec.internal_name)
                            && peer.music_jobs_v1
                            && spec.internal_name != gh_protocol::TOOL_TTS_VOICES)
                    {
                        continue;
                    }
                    if gh_protocol::is_audio_tool_name(spec.internal_name)
                        && (!peer.music_jobs_v1
                            || match spec.internal_name {
                                gh_protocol::TOOL_MUSIC_DOWNLOAD => {
                                    !peer.music_download_manage || !peer.music_engine_ready
                                }
                                gh_protocol::TOOL_TTS_SPEAK | gh_protocol::TOOL_TTS_CONTROL => {
                                    !peer.tts_ready
                                }
                                gh_protocol::TOOL_TTS_VOICES => false,
                                _ => !peer.music_engine_ready,
                            })
                    {
                        continue;
                    }
                    if gh_protocol::is_browser_tool(spec.internal_name) && !peer.browser_supported {
                        continue;
                    }
                    // Descriptions and schemas are controller data, never device-supplied instructions.
                    let mut schema = spec.base_schema.clone();
                    if single_target {
                        constrain_schema(&platform, spec.internal_name, &mut schema);
                    }
                    tools.push(gh_protocol::MCPTool {
                        name: spec.internal_name.into(),
                        description: spec.description.into(),
                        risk_level: spec.risk_level.into(),
                        input_schema: serde_json::value::to_raw_value(&schema).ok()?,
                    });
                }
                let resources = serde_json::from_str(&res).unwrap_or_default();
                let updated_at = peer
                    .mcp_updated_at
                    .load(std::sync::atomic::Ordering::Acquire);
                return Some(LiveCapabilities {
                    device: id,
                    generation,
                    updated_at,
                    tools,
                    resources,
                });
            }
            // 已就绪的 SSH 受管设备（直连或经在线宿主节点中转）按标准 SSH 8 工具集动态暴露能力。
            let ssh_rec = state.ssh_sessions.get(&id)?;
            if ssh_rec.phase != gh_protocol::SshSessionPhase::Ready
                || ssh_rec.host_key_fp.is_empty()
            {
                return None;
            }
            if let crate::fleet::SshTransportMode::HostAgent {
                ref host_agent_id,
                host_conn_gen,
                ..
            } = ssh_rec.mode
            {
                if !state
                    .hub
                    .get_peer(host_agent_id)
                    .is_some_and(|p| p.conn_gen == host_conn_gen)
                {
                    return None;
                }
            }
            let mut tools = Vec::new();
            for spec in &specs {
                if SSH_TOOL_NAMES.contains(&spec.internal_name) {
                    let mut schema = spec.base_schema.clone();
                    if single_target {
                        constrain_schema("linux", spec.internal_name, &mut schema);
                    }
                    tools.push(gh_protocol::MCPTool {
                        name: spec.internal_name.into(),
                        description: spec.description.into(),
                        risk_level: spec.risk_level.into(),
                        input_schema: serde_json::value::to_raw_value(&schema).ok()?,
                    });
                }
            }
            let resources = gh_protocol::CANONICAL_DEVICE_RESOURCES
                .iter()
                .filter(|r| matches!(r.suffix, "status" | "processes"))
                .map(|r| gh_protocol::MCPResource {
                    uri: format!("ghosthand://device/{}", r.suffix),
                    name: r.name.to_owned(),
                    mime_type: r.mime_type.to_owned(),
                })
                .collect();
            Some(LiveCapabilities {
                device: id,
                generation: ssh_rec.generation,
                updated_at: ssh_rec.connected_at,
                tools,
                resources,
            })
        })
        .collect()
}

/// 向在线目标设备（含宿主节点代理的 SSH 受管设备）下发一次性工具调用并等待真实 `MCPResult`（绝不写入 `chat_messages`）。
pub(crate) async fn dispatch_device_mcp_tool(
    state: &AppState,
    user: i64,
    device_id: &str,
    expected_generation: u64,
    internal_name: &str,
    args: Value,
    approved: bool,
    timeout_sec: u64,
) -> Result<gh_protocol::MCPResult, String> {
    if internal_name == gh_protocol::TOOL_TTS_VOICES {
        gh_music::validate_audio_args(internal_name, args.to_string().as_bytes())
            .map_err(|_| "无效的语音查询参数。")?;
    } else {
        gh_protocol::validate_base_tool(internal_name, args.to_string().as_bytes())?;
    }
    if !approved && super::mcp_approval::protected(internal_name, &args) {
        return Err("E_CONFIRM_REQUIRED".into());
    }
    let timeout_sec = timeout_sec.clamp(1, 1800);
    // 若目标设备为活跃 SSH 会话（直连或宿主节点代理），按模式分派到真实 SSH 执行器。
    if let Some(ssh_rec) = state.ssh_sessions.get(device_id) {
        if ssh_rec.generation != expected_generation
            || ssh_rec.phase != gh_protocol::SshSessionPhase::Ready
            || ssh_rec.host_key_fp.is_empty()
        {
            return Err("SSH 会话尚未通过主机身份核验。".into());
        }
        let _activity = state
            .ssh_sessions
            .begin_operation(device_id, expected_generation)
            .await
            .ok_or_else(|| "SSH 连接已变更，请重新连接。".to_owned())?;
        match ssh_rec.mode {
            crate::fleet::SshTransportMode::Direct => {
                let res = crate::fleet::execute_direct_ssh_tool(
                    state,
                    device_id,
                    ssh_rec.generation,
                    internal_name,
                    args,
                    approved,
                    timeout_sec,
                )
                .await
                .map_err(|err| {
                    if err.starts_with("E_") || err.starts_with("interpreter_not_found") {
                        format_mcp_error_code(&err)
                    } else {
                        err
                    }
                })?;
                return checked_reply(res);
            }
            crate::fleet::SshTransportMode::HostAgent {
                host_agent_id,
                host_conn_gen,
                ..
            } => {
                let Some(host_peer) = state
                    .hub
                    .get_peer(&host_agent_id)
                    .filter(|peer| peer.conn_gen == host_conn_gen)
                else {
                    return Err("目标 SSH 设备的托管宿主节点当前离线。".into());
                };
                let task_id = crate::workbench::reports::new_task_id();
                let call_id = gh_protocol::new_id();
                let rx = host_peer
                    .register_scoped_pending(
                        call_id.clone(),
                        Some(task_id.clone()),
                        crate::agents::peer::ReplySource::Ssh {
                            target: device_id.to_owned(),
                            generation: ssh_rec.generation,
                        },
                    )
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
                    timeout_sec: timeout_sec.saturating_sub(2).max(1),
                    approved,
                };
                if let Err(err) = host_peer
                    .send_zero_seq(gh_protocol::MessageType::SshMcpCall, &payload)
                    .await
                {
                    return Err(format!("向宿主节点下发 SSH 工具调用失败：{err}"));
                }
                let waited =
                    tokio::time::timeout(std::time::Duration::from_secs(timeout_sec), rx).await;
                let res = match waited {
                    Ok(Ok(r)) => r,
                    Ok(Err(_)) => return Err("宿主节点在 SSH 工具执行期间断开连接。".into()),
                    Err(_) => return Err(format!("等待 SSH 工具 {} 执行超时。", internal_name)),
                };
                if !res.error.is_empty() {
                    return Err(format_mcp_error_code(&res.error));
                }
                if !state
                    .hub
                    .get_peer(&host_agent_id)
                    .is_some_and(|p| p.conn_gen == host_conn_gen)
                    || !state.ssh_sessions.get(device_id).is_some_and(|r| {
                        r.generation == ssh_rec.generation
                            && r.phase == gh_protocol::SshSessionPhase::Ready
                    })
                {
                    return Err("SSH 会话已变更，已丢弃旧回执。".into());
                }
                return checked_reply(res);
            }
        }
    }

    let Some(peer) = state
        .hub
        .get_peer(device_id)
        .filter(|p| p.conn_gen == expected_generation)
    else {
        return Err("目标设备当前离线，无法执行该工具。".into());
    };
    if !live_capabilities(state, Some(device_id))
        .await
        .iter()
        .any(|c| c.generation == peer.conn_gen && c.supports(internal_name))
    {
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
        .register_task_pending(call_id.clone(), Some(task_id.clone()))
        .map_err(str::to_owned)?;

    let assign = gh_protocol::TaskAssignment {
        task_id: task_id.clone(),
        capability: gh_protocol::BRAIN_TASK_CAPABILITY.into(),
        lane: gh_protocol::Lane::Ui,
        title: format!("MCP:{internal_name}"),
        expires_at,
    };
    let raw_args =
        serde_json::value::to_raw_value(&args).map_err(|e| format!("序列化工具参数失败：{e}"))?;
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
    // Core requires positive, consecutive sequence numbers on all three task
    // frames. Commit the pair together, bound to the peer that owns the reply.
    let generation = peer.conn_gen;
    let dev = device_id.to_owned();
    let capture = is_capture(internal_name, &args);
    let queued = state
        .stores
        .main
        .write(move |tx| {
            let current: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM devices d
             JOIN device_credentials c ON c.device_id=d.id
             WHERE d.id=?1 AND d.conn_gen=?2 AND d.task_protocol>=2
               AND d.conn_state IN ('online','unstable') AND d.is_demo=0 AND c.revoked_at IS NULL
               AND EXISTS(SELECT 1 FROM json_each(d.mcp_tools) t
                          WHERE json_extract(t.value,'$.name')=?3))",
                rusqlite::params![dev, generation, call.tool_name],
                |r| r.get(0),
            )?;
            if !current {
                return Ok(false);
            }
            let seq =
                enqueue_outbox_in_tx(tx, &dev, gh_protocol::MessageType::TaskAssign, &assign)?;
            // Register before publishing the call so an immediate ticket request can be authenticated.
            // Never save arguments or arbitrary external tool responses in chat history.
            tx.execute(
                "INSERT INTO tasks(id,device_id,created_by,capability,state,created_at,started_at,
                       expires_at,source,lane,assign_seq,step_total,title)
                    VALUES(?1,?2,?3,?4,'running',?5,?5,?6,'mcp','ui',?7,1,?8)",
                rusqlite::params![
                    assign.task_id,
                    dev,
                    user,
                    assign.capability,
                    now,
                    expires_at,
                    seq,
                    assign.title
                ],
            )?;
            if capture {
                tx.execute(
                    "INSERT INTO brain_calls(id,task_id,tool,created_at) VALUES(?1,?2,?3,?4)",
                    rusqlite::params![call.call_id, call.task_id, call.tool_name, now],
                )?;
            }
            enqueue_outbox_in_tx(tx, &dev, gh_protocol::MessageType::McpToolCall, &call)?;
            Ok(true)
        })
        .await
        .map_err(|_| "设备工具调用入队失败。")?;
    if !queued {
        return Err("设备连接或授权发生变化，已取消工具调用。".into());
    }
    let mut lease = TemporaryCall {
        state: state.clone(),
        device: device_id.to_owned(),
        task: Some(task_id),
    };
    peer.wake_outbox();

    let waited = tokio::time::timeout(std::time::Duration::from_secs(timeout_sec), rx).await;
    let result = match waited {
        Ok(Ok(reply)) => {
            if !live_capabilities(state, Some(device_id))
                .await
                .iter()
                .any(|c| c.generation == generation && c.supports(internal_name))
            {
                return Err("设备连接或授权发生变化，已丢弃旧回执。".into());
            }
            let mut reply = reply;
            if capture
                && reply.error.is_empty()
                && reply.attachment_id.is_empty()
                && extract_desktop_jpeg_blob(state, device_id, &reply)
                    .await
                    .is_none()
            {
                reply.error = "E_UPLOAD".into();
            }
            let terminal = match crate::workbench::reports::tool_result_status(&reply).0 {
                "succeeded" => gh_protocol::TaskState::Succeeded,
                _ if reply.error == "E_CANCELLED" => gh_protocol::TaskState::Cancelled,
                "unknown" => gh_protocol::TaskState::Unknown,
                _ => gh_protocol::TaskState::Failed,
            };
            lease.release(Some(terminal)).await?;
            checked_reply(reply)
        }
        Ok(Err(_)) => Err("目标设备在工具执行期间断开连接。".into()),
        Err(_) => Err(format!("等待设备执行工具 {internal_name} 超时。")),
    };
    result
}

// The HTTP request, an SSE stream, or a resources/read deadline may disappear
// while the device is running. Drop must withdraw any outstanding assignment.
struct TemporaryCall {
    state: AppState,
    device: String,
    task: Option<String>,
}

impl TemporaryCall {
    async fn release(&mut self, terminal: Option<gh_protocol::TaskState>) -> Result<(), String> {
        let Some(id) = self.task.clone() else {
            return Ok(());
        };
        finish_temporary(&self.state, self.device.clone(), id, terminal).await?;
        self.task = None;
        Ok(())
    }
}

impl Drop for TemporaryCall {
    fn drop(&mut self) {
        if let (Some(task), Ok(handle)) = (self.task.take(), tokio::runtime::Handle::try_current())
        {
            let state = self.state.clone();
            let device = self.device.clone();
            handle.spawn(async move {
                if let Err(e) = finish_temporary(&state, device, task, None).await {
                    tracing::warn!(error=%e,"MCP cancellation deferred to task expiry");
                }
            });
        }
    }
}

async fn finish_temporary(
    state: &AppState,
    device: String,
    id: String,
    terminal: Option<gh_protocol::TaskState>,
) -> Result<(), String> {
    use gh_protocol::{ErrorCode, MessageType, TaskState};
    let dev = device.clone();
    let finishing = terminal.is_some();
    let valid = state
        .stores
        .main
        .write(move |tx| {
            let now = gh_protocol::now_unix_ms();
            let status = terminal.clone().unwrap_or(TaskState::Cancelled);
            let code = match &status {
                TaskState::Succeeded => None,
                TaskState::Cancelled => Some(ErrorCode::Cancelled),
                TaskState::Unknown => Some(ErrorCode::ExternalUnknown),
                _ => Some(ErrorCode::Internal),
            };
            let changed = tx.execute(
                "UPDATE tasks SET state=?1,finished_at=?2,stalled=0,error_code=?3
          WHERE id=?4 AND device_id=?5 AND source='mcp' AND state='running'",
                rusqlite::params![
                    crate::workbench::reports::task_state_to_str(status.clone()),
                    now,
                    code.as_ref()
                        .and_then(|v| serde_json::to_value(v).ok())
                        .and_then(|v| v.as_str().map(str::to_owned))
                        .unwrap_or_default(),
                    id,
                    dev
                ],
            )?;
            if changed == 0 {
                return Ok(false);
            }
            if terminal.is_some() {
                enqueue_outbox_in_tx(
                    tx,
                    &dev,
                    MessageType::McpTaskFinish,
                    &gh_protocol::TaskResultPayload {
                        task_id: id,
                        state: status,
                        result: None,
                        error_code: code,
                        attachment_id: String::new(),
                    },
                )?;
            } else {
                let ctrl = gh_protocol::TaskControl {
                    task_id: id,
                    force: false,
                };
                crate::workbench::tasks::withdraw(tx, &dev, &ctrl)?;
            }
            Ok(true)
        })
        .await
        .map_err(|_| "无法收尾 MCP 任务，执行结果待核实。".to_owned())?;
    state.hub.wake_outbox(&device);
    if !valid && finishing {
        return Err("MCP 任务已取消或过期。".into());
    }
    Ok(())
}

fn checked_reply(res: gh_protocol::MCPResult) -> Result<gh_protocol::MCPResult, String> {
    if !res.error.is_empty() {
        return Err(format_mcp_error_code(&res.error));
    }
    if res.attachment_id.is_empty() && res.data.as_ref().map_or(true, |v| v.get().trim() == "null")
    {
        return Err("设备未返回工具结果。".into());
    }
    Ok(res)
}

/// 将 Core 返回的标准工具错误码映射为可读错误提示，明确区分未授权、离线、超时与用户拒绝。
fn format_mcp_error_code(code: &str) -> String {
    // Surface the standard code only. Helper details may contain private paths or text.
    let code = code.split([':', ' ']).next().unwrap_or_default();
    match code {
        "E_UPLOAD" => "截图附件未能上传或校验失败（E_UPLOAD）。".into(),
        "E_EXTERNAL_UNKNOWN" => "执行结果待核实，请先检查目标设备（E_EXTERNAL_UNKNOWN）。".into(),
        "E_FS_LINE_TOO_LONG" => "文件单行超出读取上限（E_FS_LINE_TOO_LONG）。".into(),
        "E_CAP_UNSUPPORTED" => "目标设备不支持或未启用该能力（E_CAP_UNSUPPORTED）。".into(),
        "E_APPROVAL_REQUIRED" => "该操作需要明确审批授权后方可执行（E_APPROVAL_REQUIRED）。".into(),
        "E_CONFIRM_REQUIRED" => "该操作需要明确审批授权后方可执行（E_CONFIRM_REQUIRED）。".into(),
        "E_SSH_KEEPALIVE_TIMEOUT" => "SSH 远端执行超时（E_SSH_KEEPALIVE_TIMEOUT）。".into(),
        "E_SSH_DISCONNECTED" => "SSH 连接已断开（E_SSH_DISCONNECTED）。".into(),
        "E_HELPER_UNAVAILABLE" => {
            "目标设备原生 Helper/APK 尚未就绪（E_HELPER_UNAVAILABLE）。".into()
        }
        "E_DESKTOP_LOCKED" => {
            "目标设备桌面已锁定或无活跃用户会话，请先调用 desktop_rdp(action=\"unlock\") 解锁桌面后再重试（E_DESKTOP_LOCKED）。".into()
        }
        "E_BROWSER_BRIDGE_UNAVAILABLE" => {
            "未检测到已连接的 GhostHand Chrome 扩展，请打开浏览器并确认已启用「GhostHand Browser Bridge」扩展，或先调用 browser_ext_manage(action=\"install\") 安装（E_BROWSER_BRIDGE_UNAVAILABLE）。".into()
        }
        "E_BROWSER_EXTENSION_NOT_CONNECTED" => {
            "已尝试拉起目标设备的浏览器，但未检测到 GhostHand Chrome 扩展连接。请先调用 browser_ext_manage(action=\"install\") 或在工作台安装并在 chrome://extensions 中启用「GhostHand Browser Bridge」扩展后重试（E_BROWSER_EXTENSION_NOT_CONNECTED）。".into()
        }
        "E_BROWSER_NOT_INSTALLED" => {
            "目标设备未安装对应的 Chrome/Edge 浏览器，请先安装浏览器及 GhostHand 扩展后重试（E_BROWSER_NOT_INSTALLED）。".into()
        }
        "E_BROWSER_DESKTOP_LOCKED" => {
            "目标设备桌面未解锁或无活跃用户会话，无法拉起 Chrome 连接 GhostHand 扩展（E_BROWSER_DESKTOP_LOCKED）。".into()
        }
        "E_BROWSER_LAUNCH_FAILED" => {
            "未能拉起目标设备的 Chrome/Edge 浏览器，请确认已手动打开浏览器并启用 GhostHand 扩展后重试（E_BROWSER_LAUNCH_FAILED）。".into()
        }
        "E_CANCELLED" => "操作已被取消或用户拒绝（E_CANCELLED）。".into(),
        "E_TIMEOUT" => "设备执行该工具超时（E_TIMEOUT）。".into(),
        "E_BUSY" => "目标设备当前并发任务已满，请稍后重试（E_BUSY）。".into(),
        other
            if other.starts_with("E_")
                && other.len() <= 80
                && other
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_') =>
        {
            format!("设备工具执行失败（{other}）。")
        }
        _ => "设备工具执行失败。".into(),
    }
}

/// Only dedicated capture actions are allowed to request an upload ticket.
pub(crate) fn is_capture(name: &str, args: &Value) -> bool {
    name == gh_protocol::TOOL_OBSERVE
        || (name == gh_protocol::TOOL_BROWSER_ACT
            && matches!(
                args["action"].as_str(),
                Some("screenshot_tab" | "screenshot_element")
            ))
}

/// 从 `screen.observe` 返回的 `MCPResult` 中提取 Base64 JPEG 截图载荷（支持内联字段或附件读取）。
pub(crate) async fn extract_desktop_jpeg_blob(
    state: &AppState,
    device: &str,
    res: &gh_protocol::MCPResult,
) -> Option<String> {
    if let Some(raw) = res.data.as_deref() {
        if let Ok(val) = serde_json::from_str::<Value>(raw.get()) {
            for key in ["image_base64", "jpeg_base64", "jpeg", "blob", "data"] {
                if let Some(s) = val.get(key).and_then(Value::as_str) {
                    let s = s.strip_prefix("data:image/jpeg;base64,").unwrap_or(s);
                    if s.len() > 4 * gh_protocol::MAX_SCREENSHOT_SIZE.div_ceil(3) {
                        continue;
                    }
                    use base64::Engine as _;
                    if let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(s) {
                        if decoded.len() <= gh_protocol::MAX_SCREENSHOT_SIZE
                            && decoded.starts_with(&[255, 216, 255])
                        {
                            return Some(s.to_owned());
                        }
                    }
                }
            }
        }
    }
    if !res.attachment_id.is_empty() {
        let (device, task, file, call) = (
            device.to_owned(),
            res.task_id.clone(),
            res.attachment_id.clone(),
            res.call_id.clone(),
        );
        let allowed = state.stores.main.read(move |db| db.query_row(
            "SELECT EXISTS(SELECT 1 FROM attachments a JOIN tasks t ON t.id=a.task_id
             JOIN device_credentials c ON c.device_id=t.device_id WHERE a.id=?1 AND a.task_id=?2
             AND t.device_id=?3 AND c.revoked_at IS NULL AND a.size BETWEEN 1 AND ?4 AND a.upload_id=?5
             AND a.mime='image/jpeg' AND ((t.source='mcp' AND t.state='succeeded')
                OR (t.source='brain' AND t.state='running' AND t.expires_at>?6))
             AND EXISTS (SELECT 1 FROM brain_calls b WHERE b.task_id=t.id AND b.id=a.upload_id
                AND b.tool IN ('screen.observe','browser.act') AND json_extract(b.result_json,'$.attachment_id')=a.id))",
            rusqlite::params![file,task,device,gh_protocol::MAX_SCREENSHOT_SIZE as i64,call,gh_protocol::now_unix_ms()], |r| r.get::<_,bool>(0),
        )).await.ok()?;
        if !allowed {
            return None;
        }
        if let Ok(Some(bytes)) =
            crate::workbench::attachments::read(state, &res.attachment_id, false).await
        {
            use base64::Engine as _;
            if bytes.len() > gh_protocol::MAX_SCREENSHOT_SIZE
                || !bytes.starts_with(&[255, 216, 255])
            {
                return None;
            }
            return Some(base64::engine::general_purpose::STANDARD.encode(&bytes));
        }
    }
    None
}

// Keep paths, local filenames, session identifiers and provider details out
// of the read-only status resource, including the nested playback snapshot.
fn public_playback_status(value: &Value) -> Value {
    let select = |data: &Value| {
        let mut status = json!({});
        for key in ["title", "artist"] {
            if let Some(s) = data[key].as_str().filter(|s| {
                s.chars().count() <= 200
                    && !s.chars().any(char::is_control)
                    && !s.contains(['/', '\\'])
                    && !s.contains("://")
            }) {
                status[key] = json!(s);
            }
        }
        for key in [
            "status",
            "state",
            "engine",
            "position_ms",
            "duration_ms",
            "volume_pct",
            "requested_quality",
            "actual_quality",
            "format",
            "has_lyric",
            "save_state",
            "marquee_mode",
            "platform",
            "bitrate_kbps",
        ] {
            if let Some(v) = data.get(key).filter(|v| {
                v.is_boolean()
                    || v.is_number()
                    || v.as_str().is_some_and(|s| {
                        s.len() <= 64
                            && s.bytes().all(|b| {
                                b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')
                            })
                    })
            }) {
                status[key] = v.clone();
            }
        }
        status
    };
    let mut result = select(value);
    if value["playback"].is_object() {
        result["playback"] = select(&value["playback"]);
        for k in ["title", "artist"] {
            if result[k].is_null() {
                let v = result["playback"][k].clone();
                if !v.is_null() {
                    result[k] = v;
                }
            }
        }
    }
    result
}

fn redact_resource(value: &mut Value) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(redact_resource),
        Value::Object(map) => {
            map.retain(|key, _| {
                let key = key.to_ascii_lowercase().replace(['_', '-'], "");
                !matches!(
                    key.as_str(),
                    "args"
                        | "argv"
                        | "arguments"
                        | "cmdline"
                        | "commandline"
                        | "command"
                        | "env"
                        | "environment"
                        | "headers"
                        | "authorization"
                        | "url"
                ) && ![
                    "password",
                    "passwd",
                    "secret",
                    "token",
                    "cookie",
                    "credential",
                    "apikey",
                    "privatekey",
                    "sessionid",
                    "accesskey",
                    "authorization",
                ]
                .iter()
                .any(|part| key.contains(*part))
            });
            map.values_mut().for_each(redact_resource);
        }
        _ => {}
    }
}

async fn audio_call(state: &AppState, user: i64, device: &Value, name: &str, args: Value) -> Value {
    let id = device["id"].as_str().unwrap_or_default();
    if !matches!(device["platform"].as_str(), Some("windows" | "android"))
        || device["ssh_managed"] == true
    {
        return tool_error("该设备不支持音频功能。");
    }
    let action = name.replace('_', ".");
    if gh_music::validate_audio_args(&action, args.to_string().as_bytes()).is_err() {
        return tool_error("无效的音频参数。");
    }
    if let Err(e) = super::mcp_approval::authorize(state, user, device, &action, &args).await {
        return tool_error(&e);
    }
    match audio_request(
        state,
        user,
        id,
        &action,
        args,
        None,
        device["capability_generation"].as_u64(),
        false,
    )
    .await
    {
        Ok(v) => tool_result(v),
        Err(e) => tool_error(&e),
    }
}

/// Shared transport for chat and external audio calls. Bind the capability,
/// live connection and (for chat) active task to the same database snapshot.
pub(crate) async fn audio_request(
    state: &AppState,
    user: i64,
    device: &str,
    action: &str,
    args: Value,
    chat: Option<&str>,
    expected_generation: Option<u64>,
    resource: bool,
) -> Result<Value, String> {
    if !gh_protocol::is_audio_tool_name(action)
        || (resource
            && (!matches!(action, "tts.control" | "music.control") || args["action"] != "status"))
        || gh_music::validate_audio_args(action, args.to_string().as_bytes()).is_err()
    {
        return Err("无效的音频参数。".into());
    }
    let spec = gh_protocol::find_canonical_tool_by_external(&action.replace('.', "_"))
        .ok_or("未知音频工具。")?;
    if !args.as_object().is_some_and(|obj| {
        obj.keys()
            .all(|k| spec.base_schema["properties"].get(k).is_some())
    }) {
        return Err("无效的音频字段。".into());
    }
    let peer = state.hub.get_peer(device).ok_or("目标设备当前离线。")?;
    let generation = peer.conn_gen;
    if expected_generation.is_some_and(|g| g != generation) {
        return Err("音频连接已更换。".into());
    }
    let task = chat.map(str::to_owned);
    let dev = device.to_owned();
    let tool = action.to_owned();
    let authorized=state.stores.main.read(move|conn|{
        let tx=conn.unchecked_transaction()?;
        if !crate::music::sync::eligible(&tx,&dev,Some(generation))? {return Ok(false);}
        tx.query_row("SELECT EXISTS(SELECT 1 FROM devices d WHERE d.id=?1
             AND EXISTS(SELECT 1 FROM json_each(d.mcp_tools) m WHERE json_extract(m.value,'$.name')=?2)
             AND (?3 IS NULL OR EXISTS(SELECT 1 FROM tasks t WHERE t.id=?3 AND t.created_by=?4
                 AND t.state='running' AND t.expires_at>?5 AND t.source IN ('brain','chat')
                 AND (t.device_id='__chat__' OR EXISTS(SELECT 1 FROM device_credentials c
                    WHERE c.device_id=t.device_id AND c.revoked_at IS NULL)))))",
             rusqlite::params![dev,tool,task,user,gh_protocol::now_unix_ms()], |r|r.get::<_,bool>(0))
    }).await.map_err(|_|"无法核验音频能力。")?;
    if !authorized
        || !state
            .hub
            .get_peer(device)
            .is_some_and(|p| p.conn_gen == generation)
    {
        return Err("设备未声明该音频能力、连接已更换或任务已停止。".into());
    }
    match action {
        "tts.speak" | "tts.control" => speech_request(&peer, action, &args, resource).await,
        "tts.voices" => {
            let reply =
                dispatch_device_mcp_tool(state, user, device, generation, action, args, false, 15)
                    .await?;
            reply
                .data
                .as_deref()
                .and_then(|v| serde_json::from_str::<Value>(v.get()).ok())
                .filter(|v| v["voices"].is_array())
                .ok_or_else(|| "节点未返回有效音色列表。".to_owned())
        }
        "music.control" if args["action"] == "status" => {
            state.music_requests.playback_status(&peer, user).await
        }
        _ => music_request(state, user, &peer, action, args).await,
    }
}

// Speech is transient. Do not retain source text, subtitles or local input paths in the
// music request history, SSE or a replayable outbox.
async fn speech_request(
    peer: &crate::agents::ConnectedPeer,
    action: &str,
    args: &Value,
    resource: bool,
) -> Result<Value, String> {
    use std::time::Duration;
    if !peer.tts_ready || !peer.music_jobs_v1 {
        return Err("设备未启用朗读通道。".into());
    }
    let id = format!("tts_{}", gh_protocol::new_id());
    let reply = peer.register_scoped_pending(
        id.clone(),
        Some(id.clone()),
        crate::agents::peer::ReplySource::Speech,
    )?;
    let secs = if resource {
        4
    } else if action == "tts.control" {
        15
    } else {
        90
    };
    let payload = json!({"request_id":id, "action":action, "args":args,
        "deadline_ms":gh_protocol::now_unix_ms() + (secs * 1000) as i64});
    let result = tokio::time::timeout(Duration::from_secs(secs + 1), async {
        peer.send_zero_seq(gh_protocol::MessageType::MusicRequest, &payload)
            .await?;
        reply.await.map_err(|_| "朗读期间设备已断开。".to_owned())
    })
    .await
    .map_err(|_| "等待朗读回执超时。")??;
    if !result.error.is_empty() {
        return Err(format_mcp_error_code(&result.error));
    }
    let data: Value = result
        .data
        .as_ref()
        .and_then(|r| serde_json::from_str(r.get()).ok())
        .ok_or("朗读回执为空。")?;
    let mut out = json!({});
    for key in [
        "status",
        "state",
        "chunk_index",
        "total_chunks",
        "position_ms",
        "duration_ms",
        "volume_pct",
        "marquee_mode",
        "voice",
        "voice_label",
        "rate",
        "pitch",
        "total_chars",
        "error_code",
        "save_state",
        "estimated_duration_ms",
        "music_policy_applied",
        "music_policy",
        "source",
        "title",
        "save_audio_path",
        "saved_audio_path",
        "session_id",
    ] {
        if resource
            && matches!(
                key,
                "title" | "save_audio_path" | "saved_audio_path" | "session_id"
            )
        {
            continue;
        }
        let val = &data[key];
        if val.is_number()
            || val.is_boolean()
            || val.as_str().is_some_and(|s| {
                s.len() <= 1024 && !s.contains("://") && !s.chars().any(char::is_control)
            })
        {
            out[key] = val.clone();
        }
    }
    if out.as_object().is_some_and(|obj| obj.is_empty()) {
        return Err("朗读回执无有效字段。".into());
    }
    Ok(out)
}

async fn music_request(
    state: &AppState,
    user: i64,
    peer: &crate::agents::ConnectedPeer,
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
    let device = peer.device_id.as_str();
    if !peer.music_jobs_v1
        || !peer.music_engine_ready
        || (action == "music.download" && !peer.music_download_manage)
    {
        return Err(err(MusicRequestError::DeviceUnavailable));
    }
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
            peer.music_strict_quality,
        )
        .await
        .map_err(err)?;
    if new {
        service
            .dispatch(peer, &dto, args, None)
            .await
            .map_err(err)?;
    }
    let wait = async {
        // Disconnect recovery can settle a request without emitting another live event.
        let mut poll = tokio::time::interval(Duration::from_secs(2));
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = poll.tick() => {}
                event = events.recv() => match event {
                Ok(CoreSseEvent::MusicRequest {
                    request_id, state, ..
                }) if request_id == dto.request_id
                    && !matches!(state.as_str(), "accepted" | "sent" | "running") => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(_) => return Err("音乐事件流已关闭。".to_owned()),
                _ => continue,
                },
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
        Duration::from_millis(gh_protocol::music_action_timeout_ms(action) as u64 + 5000),
        wait,
    )
    .await
    .unwrap_or_else(|_| Err(format!("等待节点回执超时，请核对请求 {}。", dto.request_id)))
}
