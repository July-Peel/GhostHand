//! OpenAI Responses HTTP 接口客户端与工具名双向映射（方法文件仅含逻辑，模型位于 `models.rs`）。

use std::collections::HashMap;
use std::time::Duration;

use gh_protocol::MCPTool;
use serde_json::{json, Value};
use url::Url;

use crate::brain::models::{BrainToolCall, BrainTurnOutcome};

/// 将用户配置的 LLM Base URL 规范化为 `/v1/responses` 完整接口地址（对齐 Go `brain.endpointFor`）。
pub fn resolve_responses_url(raw_endpoint: &str) -> Result<String, String> {
    let trimmed = raw_endpoint.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 {
        return Err("请输入有效的 HTTP 或 HTTPS 模型接口地址。".into());
    }
    let mut url = Url::parse(trimmed).map_err(|_| "模型接口地址格式无效。".to_owned())?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("模型接口地址仅支持不带凭据和查询参数的 HTTP/HTTPS 地址。".into());
    }
    let mut path = url.path().trim_end_matches('/').to_owned();
    for suffix in ["/responses", "/models"] {
        if let Some(stripped) = path.strip_suffix(&format!("/v1{suffix}")) {
            path = format!("{stripped}/v1");
            break;
        }
    }
    if !path.ends_with("/v1") {
        path.push_str("/v1");
    }
    url.set_path(&format!("{path}/responses"));
    Ok(url.to_string())
}

/// 将 MCP 工具名转换为 OpenAI Responses 合法函数名（`.` 替换为 `_`）。
pub fn sanitize_tool_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// 将设备上报的 `MCPTool` 列表构造为 Responses API 的 `tools` 数组及反向名称映射表。
pub fn build_response_tools(tools: &[MCPTool]) -> (Vec<Value>, HashMap<String, String>) {
    let mut out = Vec::with_capacity(tools.len());
    let mut reverse_map = HashMap::with_capacity(tools.len());
    for tool in tools {
        let api_name = sanitize_tool_name(&tool.name);
        let schema: Value = serde_json::from_str(tool.input_schema.get())
            .unwrap_or_else(|_| json!({ "type": "object", "properties": {} }));
        reverse_map.insert(api_name.clone(), tool.name.clone());
        out.push(json!({
            "type": "function",
            "name": api_name,
            "description": tool.description,
            "parameters": schema,
            "strict": false
        }));
    }
    (out, reverse_map)
}

/// 调用 OpenAI Responses 接口执行单轮推理并解析文本、工具调用与 Token 统计。
#[allow(clippy::too_many_arguments)]
pub async fn call_openai_responses(
    base_url: &str,
    api_key: &str,
    model: &str,
    instructions: &str,
    input_items: &[Value],
    tools: &[Value],
    name_map: &HashMap<String, String>,
) -> Result<BrainTurnOutcome, String> {
    let url = resolve_responses_url(base_url)?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(45))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| format!("初始化 HTTP 客户端失败：{e}"))?;

    let mut body = json!({
        "model": model,
        "instructions": instructions,
        "input": input_items,
        "store": false
    });
    if !tools.is_empty() {
        body["tools"] = Value::Array(tools.to_vec());
    }

    let mut req = client.post(&url).json(&body);
    if !api_key.trim().is_empty() {
        req = req.bearer_auth(api_key.trim());
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("调用模型接口失败：{e}"))?;
    let status = resp.status();
    let text_body = resp
        .text()
        .await
        .map_err(|e| format!("读取模型响应失败：{e}"))?;
    if !status.is_success() {
        let brief: String = text_body.chars().take(240).collect();
        return Err(format!("模型接口返回 HTTP {}：{}", status.as_u16(), brief));
    }

    let parsed: Value =
        serde_json::from_str(&text_body).map_err(|_| "模型接口返回了无法解析的 JSON。".to_owned())?;

    let mut reply_parts = Vec::new();
    let mut calls = Vec::new();
    if let Some(outputs) = parsed.get("output").and_then(|v| v.as_array()) {
        for item in outputs {
            match item.get("type").and_then(|v| v.as_str()).unwrap_or("") {
                "message" => {
                    if let Some(contents) = item.get("content").and_then(|v| v.as_array()) {
                        for part in contents {
                            if matches!(
                                part.get("type").and_then(|v| v.as_str()),
                                Some("output_text" | "text")
                            ) {
                                if let Some(t) = part.get("text").and_then(|v| v.as_str()) {
                                    if !t.is_empty() {
                                        reply_parts.push(t.to_owned());
                                    }
                                }
                            }
                        }
                    }
                }
                "function_call" => {
                    let call_id = item
                        .get("call_id")
                        .or_else(|| item.get("id"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_owned();
                    let api_name = item
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_owned();
                    let raw_args = item
                        .get("arguments")
                        .and_then(|v| v.as_str())
                        .unwrap_or("{}");
                    let arguments = serde_json::from_str::<Value>(raw_args)
                        .unwrap_or_else(|_| json!({}));
                    if !call_id.is_empty() && !api_name.is_empty() {
                        let tool_name = name_map
                            .get(&api_name)
                            .cloned()
                            .unwrap_or_else(|| api_name.replace('_', "."));
                        calls.push(BrainToolCall {
                            call_id,
                            api_name,
                            tool_name,
                            arguments,
                        });
                    }
                }
                _ => {}
            }
        }
    }

    if reply_parts.is_empty() {
        if let Some(top_text) = parsed.get("output_text").and_then(|v| v.as_str()) {
            if !top_text.trim().is_empty() {
                reply_parts.push(top_text.to_owned());
            }
        }
    }

    let usage = parsed.get("usage");
    let input_tokens = usage
        .and_then(|u| u.get("input_tokens"))
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let cached_tokens = usage
        .and_then(|u| u.pointer("/input_tokens_details/cached_tokens"))
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let output_tokens = usage
        .and_then(|u| u.get("output_tokens"))
        .and_then(|v| v.as_i64())
        .unwrap_or(0);

    Ok(BrainTurnOutcome {
        text: reply_parts.join("\n"),
        calls,
        input_tokens,
        cached_tokens,
        output_tokens,
    })
}
