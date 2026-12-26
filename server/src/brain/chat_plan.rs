//! 随意闲聊工具集、跨设备 `@设备` 调用规划与有序并发分组逻辑（对齐 Go `free_chat.go` / `chat_tools.go`）。

use std::collections::{BTreeSet, HashMap};

use gh_protocol::{MCPTool, TOOL_CONFIRM, TOOL_MUSIC_SEARCH, TOOL_STATUS, TOOL_TTS_VOICES};
use serde_json::{json, value::RawValue, Value};

use crate::brain::chat_plan_models::PlannedChatCall;
use crate::brain::models::BrainToolCall;

/// 构造随意闲聊（`__chat__`）本轮可用的寻址工具集合（只开放已核准的全局查询、人工确认与跨设备只读工具）。
pub fn build_free_chat_tools() -> Vec<MCPTool> {
    vec![
        MCPTool {
            name: "devices_list".into(),
            description: "列出当前可见设备及其在线状态、分组与基础信息。".into(),
            risk_level: "read_only".into(),
            input_schema: RawValue::from_string(
                json!({
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                })
                .to_string(),
            )
            .expect("valid json"),
        },
        MCPTool {
            name: TOOL_CONFIRM.into(),
            description: "在执行高风险或需人工决策的步骤前请求管理员明确确认。".into(),
            risk_level: "high".into(),
            input_schema: RawValue::from_string(
                json!({
                    "type": "object",
                    "properties": {
                        "device_id": { "type": "string", "description": "可选的目标设备 ID 或唯一名称" },
                        "summary": { "type": "string", "description": "向管理员展示的确认说明" }
                    },
                    "required": ["summary"]
                })
                .to_string(),
            )
            .expect("valid json"),
        },
        addressed_tool(
            TOOL_STATUS,
            "查询指定设备状态。支持实时查询时返回节点采样数据，否则返回最近上报的快照。Core 进程占用与整机占用需区分。",
            "read_only",
            json!({
                "type": "object",
                "properties": {
                    "include_disks": { "type": "boolean" },
                    "include_network": { "type": "boolean" }
                }
            }),
            true,
        ),
        addressed_tool(
            TOOL_MUSIC_SEARCH,
            "在指定在线设备上检索音乐曲目。",
            "read_only",
            json!({
                "type": "object",
                "properties": {
                    "keyword": { "type": "string" },
                    "platform": { "type": "string" },
                    "page": { "type": "integer" },
                    "limit": { "type": "integer" }
                },
                "required": ["keyword"]
            }),
            true,
        ),
        addressed_tool(
            TOOL_TTS_VOICES,
            "查询指定在线设备可用的 TTS 语音列表。",
            "read_only",
            json!({
                "type": "object",
                "properties": {
                    "locale": { "type": "string" }
                }
            }),
            true,
        ),
    ]
}

/// 为工具 Schema 注入 `device_id` 寻址字段，并在 `require_device` 为真时标记为必填。
pub fn addressed_tool(
    name: &str,
    description: &str,
    risk_level: &str,
    mut schema: Value,
    require_device: bool,
) -> MCPTool {
    if let Some(obj) = schema.as_object_mut() {
        let props = obj
            .entry("properties")
            .or_insert_with(|| Value::Object(serde_json::Map::new()));
        if let Some(map) = props.as_object_mut() {
            map.insert(
                "device_id".into(),
                json!({
                    "type": "string",
                    "minLength": 1,
                    "maxLength": 80,
                    "description": "目标设备 ID 或唯一设备名称"
                }),
            );
        }
        if require_device {
            let req = obj
                .entry("required")
                .or_insert_with(|| Value::Array(Vec::new()));
            if let Some(arr) = req.as_array_mut() {
                if !arr.iter().any(|v| v.as_str() == Some("device_id")) {
                    arr.push(Value::String("device_id".into()));
                }
            }
        }
    }
    MCPTool {
        name: name.into(),
        description: description.into(),
        risk_level: risk_level.into(),
        input_schema: RawValue::from_string(schema.to_string()).expect("valid json"),
    }
}

/// 将本轮模型输出的工具调用解析为带明确目标设备和原始下标的规划项；禁止猜测歧义或越权目标。
pub fn plan_chat_calls(
    source: &str,
    current_device_id: &str,
    allowed_mention_ids: &BTreeSet<String>,
    name_to_id: &HashMap<String, Option<String>>,
    raw_calls: Vec<BrainToolCall>,
) -> Vec<PlannedChatCall> {
    let is_free_chat = source == "chat";
    raw_calls
        .into_iter()
        .enumerate()
        .map(|(idx, call)| {
            let mut args = call.arguments;
            // An explicit but malformed address must never default to the current device.
            if args.get("device_id").is_some_and(|v| {
                !v.as_str().is_some_and(|s| {
                    let id = s.trim();
                    !id.is_empty() && id.chars().count() <= 80 && !id.chars().any(char::is_control)
                })
            }) {
                return PlannedChatCall {
                    original_index: idx,
                    call_id: call.call_id,
                    api_name: call.api_name,
                    tool_name: call.tool_name,
                    target_device_id: String::new(),
                    arguments: args,
                    plan_error: Some("目标设备标识无效。".to_owned()),
                };
            }
            let requested_target = args
                .as_object_mut()
                .and_then(|m| m.remove("device_id"))
                .and_then(|v| v.as_str().map(|s| s.trim().to_owned()))
                .filter(|s| !s.is_empty());

            if call.tool_name == "devices_list" {
                return PlannedChatCall {
                    original_index: idx,
                    call_id: call.call_id,
                    api_name: call.api_name,
                    tool_name: call.tool_name,
                    target_device_id: String::new(),
                    arguments: args,
                    plan_error: None,
                };
            }

            if call.tool_name == TOOL_CONFIRM && requested_target.is_none() {
                return PlannedChatCall {
                    original_index: idx,
                    call_id: call.call_id,
                    api_name: call.api_name,
                    tool_name: call.tool_name,
                    target_device_id: current_device_id.to_owned(),
                    arguments: args,
                    plan_error: None,
                };
            }

            let resolved = match requested_target {
                None => {
                    if is_free_chat {
                        Err("随意闲聊调用设备工具必须明确提供 device_id。".to_owned())
                    } else {
                        Ok(current_device_id.to_owned())
                    }
                }
                Some(raw_target) => match name_to_id.get(&raw_target) {
                    Some(Some(id)) => Ok(id.clone()),
                    Some(None) => Err(format!(
                        "存在多台名为「{raw_target}」的同名设备，请使用明确设备 ID。"
                    )),
                    None if raw_target==current_device_id || allowed_mention_ids.contains(&raw_target)=>Ok(raw_target),
                    None => Err("目标设备不存在或已不可用。".to_owned()),
                },
            };

            match resolved {
                Err(msg) => PlannedChatCall {
                    original_index: idx,
                    call_id: call.call_id,
                    api_name: call.api_name,
                    tool_name: call.tool_name,
                    target_device_id: String::new(),
                    arguments: args,
                    plan_error: Some(msg),
                },
                Ok(target_id) => {
                    let allowed = if is_free_chat {
                        target_id != crate::agents::inventory::FREE_CHAT_DEVICE_ID
                    } else {
                        target_id == current_device_id || allowed_mention_ids.contains(&target_id)
                    };
                    let plan_error = if allowed {
                        None
                    } else {
                        Some(format!(
                            "目标设备 {target_id} 未在本轮消息中通过 @ 明确引用，已拒绝跨设备调用。"
                        ))
                    };
                    PlannedChatCall {
                        original_index: idx,
                        call_id: call.call_id,
                        api_name: call.api_name,
                        tool_name: call.tool_name,
                        target_device_id: target_id,
                        arguments: args,
                        plan_error,
                    }
                }
            }
        })
        .collect()
}

/// 合并基础工具与来自在线/被引用设备的真实 `mcp_tools`，统一注入 `device_id` 寻址字段并保留更高风险等级（对齐 H02.7）。
pub fn merge_addressed_device_tools(
    base_tools: Vec<MCPTool>,
    device_tools: Vec<MCPTool>,
    require_device: bool,
) -> Vec<MCPTool> {
    let mut merged: HashMap<String, MCPTool> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    for t in base_tools {
        if !merged.contains_key(&t.name) {
            order.push(t.name.clone());
        }
        merged.insert(t.name.clone(), t);
    }
    for t in device_tools {
        let schema: Value = serde_json::from_str(t.input_schema.get()).unwrap_or_else(|_| {
            json!({
                "type": "object",
                "properties": {}
            })
        });
        let addr_tool = addressed_tool(
            &t.name,
            &t.description,
            &t.risk_level,
            schema,
            require_device,
        );
        if let Some(existing) = merged.get_mut(&t.name) {
            if t.name==TOOL_STATUS {
                *existing=addr_tool;
                continue;
            }
            // 若同名工具在不同设备上存在更高风险标记，必须按更高风险处理以强制审批。
            if is_high_risk_level(&addr_tool.risk_level) {
                existing.risk_level = addr_tool.risk_level;
            }
        } else {
            order.push(t.name.clone());
            merged.insert(t.name.clone(), addr_tool);
        }
    }
    order
        .into_iter()
        .filter_map(|name| merged.remove(&name))
        .collect()
}

/// Use the controller's canonical classification even if a device reports a lower risk.
pub(crate) fn controller_risk(tool: &str) -> &'static str {
    static RISKS: std::sync::OnceLock<HashMap<&'static str, &'static str>> =
        std::sync::OnceLock::new();
    RISKS
        .get_or_init(|| {
            gh_protocol::canonical_external_tools()
                .into_iter()
                .map(|spec| (spec.internal_name, spec.risk_level))
                .collect()
        })
        .get(tool)
        .copied()
        .unwrap_or("high")
}

fn contains_sensitive_text(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    [
        "bearer ",
        "authorization:",
        "set-cookie:",
        "cookie:",
        "password=",
        "passwd=",
        "token=",
        "api_key=",
        "apikey=",
        "-----begin private key",
        "-----begin openssh private key",
    ]
    .iter()
    .any(|marker| lower.contains(*marker))
}

pub(crate) fn safe_approval_text(raw: &str) -> String {
    if contains_sensitive_text(raw) {
        return "说明中含有敏感信息，已隐藏。请核实具体操作后再决定。".to_owned();
    }
    super::session_context::limit_utf8_chars(raw, 4096)
}

pub(crate) fn approval_arguments(value: &serde_json::Value) -> serde_json::Value {
    let mut args = value.clone();
    fn redact(value: &mut Value) {
        match value {
            Value::String(raw) if contains_sensitive_text(raw) => *raw = "[已隐藏]".into(),
            Value::Array(items) => items.iter_mut().for_each(redact),
            Value::Object(map) => {
                for (key, item) in map {
                    let key = key.to_ascii_lowercase().replace(['_', '-'], "");
                    if [
                        "password",
                        "passwd",
                        "secret",
                        "token",
                        "cookie",
                        "credential",
                        "apikey",
                        "privatekey",
                        "accesskey",
                        "authorization",
                        "sessionid",
                    ]
                    .iter()
                    .any(|part| key.contains(*part))
                        || matches!(
                            key.as_str(),
                            "auth"
                                | "headers"
                                | "env"
                                | "environment"
                                | "body"
                                | "clipboard"
                                | "text"
                                | "content"
                                | "value"
                        )
                    {
                        *item = json!("[已隐藏]");
                    } else if let Some(raw) = item
                        .as_str()
                        .filter(|s| s.starts_with("https://") || s.starts_with("http://"))
                    {
                        *item = json!(url::Url::parse(raw)
                            .map(|u| u.origin().ascii_serialization())
                            .unwrap_or_default());
                    } else {
                        redact(item);
                    }
                }
            }
            _ => {}
        }
    }
    redact(&mut args);
    args
}

/// 判断工具风险级别是否属于高风险（兼容 `"high"`、`"high_risk"` 与 Go 风险级 `"system"`）。
pub fn is_high_risk_level(risk: &str) -> bool {
    risk.eq_ignore_ascii_case("high")
        || risk.eq_ignore_ascii_case("high_risk")
        || risk.eq_ignore_ascii_case("system")
}

pub(crate) fn is_read_only_call(
    call: &PlannedChatCall,
    tool_risks: &HashMap<String, String>,
) -> bool {
    let canonical = controller_risk(&call.tool_name);
    !crate::integrations::mcp_approval::protected(&call.tool_name, &call.arguments)
        && canonical == "read_only"
        && tool_risks.get(&call.tool_name).map(String::as_str).unwrap_or(canonical) == "read_only"
        && call.arguments["from_clipboard"] != true
        && call.arguments.get("file_path").is_none()
        && call.arguments.get("save_audio_path").is_none()
        && call.arguments["overwrite"] != true
}

/// 仅只读请求可跨设备并发，审批和交互步骤始终保持模型给出的原序。
pub fn should_serialize_calls(
    planned: &[PlannedChatCall],
    tool_risks: &HashMap<String, String>,
) -> bool {
    if planned.iter().any(|c| c.plan_error.is_none() && !is_read_only_call(c, tool_risks)) {
        return true;
    }
    let distinct: BTreeSet<&str> = planned
        .iter()
        .filter(|c| c.plan_error.is_none() && !c.target_device_id.is_empty())
        .map(|c| c.target_device_id.as_str())
        .collect();
    distinct.len() < 2
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 校验跨设备规划的歧义拒绝、越权拒绝、并发分组判定及原始下标保留。
    #[test]
    fn chat_plan_enforces_mentions_ambiguity_and_ordering() {
        let mut allowed = BTreeSet::new();
        allowed.insert("DEV_B".into());
        let mut names = HashMap::new();
        names.insert("DupName".into(), None);
        names.insert("OfficePC".into(), Some("DEV_B".into()));

        let calls = vec![
            BrainToolCall {
                call_id: "c1".into(),
                api_name: "device_get_status".into(),
                tool_name: "device.get_status".into(),
                arguments: json!({ "device_id": "OfficePC" }),
            },
            BrainToolCall {
                call_id: "c2".into(),
                api_name: "device_get_status".into(),
                tool_name: "device.get_status".into(),
                arguments: json!({ "device_id": "DupName" }),
            },
            BrainToolCall {
                call_id: "c3".into(),
                api_name: "device_get_status".into(),
                tool_name: "device.get_status".into(),
                arguments: json!({}),
            },
            BrainToolCall {
                call_id: "c4".into(),
                api_name: "device_get_status".into(),
                tool_name: "device.get_status".into(),
                arguments: json!({ "device_id": "DEV_UNMENTIONED" }),
            },
        ];

        let planned = plan_chat_calls("brain", "DEV_A", &allowed, &names, calls);
        assert_eq!(planned.len(), 4);
        assert_eq!(planned[0].original_index, 0);
        assert_eq!(planned[0].target_device_id, "DEV_B");
        assert!(planned[0].plan_error.is_none());
        assert!(planned[1].plan_error.is_some());
        assert_eq!(planned[2].target_device_id, "DEV_A");
        assert!(planned[2].plan_error.is_none());
        assert!(planned[3].plan_error.is_some());
        let empty_risks = HashMap::new();
        assert!(!should_serialize_calls(&planned, &empty_risks));
        let mut high_risks = HashMap::new();
        high_risks.insert("device.get_status".into(), "high_risk".into());
        assert!(should_serialize_calls(&planned, &high_risks));
    }
}
