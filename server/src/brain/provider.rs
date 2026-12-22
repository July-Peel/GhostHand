//! OpenAI Responses HTTP 接口客户端与工具名双向映射（方法文件仅含逻辑，模型位于 `models.rs`）。

use std::collections::HashMap;
use std::time::Duration;

use gh_protocol::MCPTool;
use serde_json::{json, Value};
use url::Url;

use crate::brain::models::{BrainToolCall, BrainTurnOutcome, PersistedLlmSession};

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
        let mut api_name: String = sanitize_tool_name(&tool.name).chars().take(64).collect();
        if api_name.is_empty() {
            continue;
        }
        if reverse_map.contains_key(&api_name) {
            let hash = gh_protocol::sha256_hex(tool.name.as_bytes());
            api_name = format!("{}_{}", &api_name[..api_name.len().min(53)], &hash[..10]);
            if reverse_map.contains_key(&api_name) {
                continue;
            }
        }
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
    session: &mut PersistedLlmSession,
) -> Result<BrainTurnOutcome, String> {
    let url = resolve_responses_url(base_url)?;
    let mut body = json!({
        "model": model,
        "instructions": instructions,
        "input": input_items,
        "store": false, "include":["reasoning.encrypted_content"]
    });
    if !tools.is_empty() {
        body["tools"] = Value::Array(tools.to_vec());
    }

    let parsed = request(&url, api_key, body, session, false).await?;
    if parsed
        .get("status")
        .and_then(Value::as_str)
        .is_some_and(|s| s != "completed")
    {
        return Err("模型未完成本轮请求。".into());
    }

    let mut reply_parts = Vec::new();
    let mut calls = Vec::new();
    let mut seen = std::collections::HashSet::new();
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
                    let raw_args = match item.get("arguments") {
                        None => "{}",
                        Some(Value::String(args)) => args,
                        _ => return Err("模型返回了无效的工具参数。".into()),
                    };
                    let arguments = serde_json::from_str::<Value>(raw_args)
                        .ok()
                        .filter(Value::is_object)
                        .ok_or("模型返回了无效的工具参数。")?;
                    if call_id.is_empty() || api_name.is_empty() || !seen.insert(call_id.clone()) {
                        return Err("模型工具调用标识无效或重复。".into());
                    }
                    {
                        let tool_name = name_map
                            .get(&api_name)
                            .cloned()
                            .ok_or("模型返回了未授权的工具名称。")?;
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

    if calls.is_empty() && reply_parts.iter().all(|v| v.trim().is_empty()) {
        return Err("模型没有返回有效内容。".into());
    }
    let (input_tokens, cached_tokens, output_tokens) = usage(&parsed);
    Ok(BrainTurnOutcome {
        text: reply_parts.join("\n"),
        calls,
        input_tokens,
        cached_tokens,
        output_tokens,
    })
}

pub(super) const OVERFLOW: &str = "模型上下文长度超出限制。";
pub(super) const NO_VISION: &str = "当前模型不支持图片输入。";
fn usage(response: &Value) -> (i64, i64, i64) {
    let usage = &response["usage"];
    let tokens = |v: &Value| v.as_i64().unwrap_or_default().max(0);
    let input = tokens(&usage["input_tokens"]);
    let cached = tokens(&usage["input_tokens_details"]["cached_tokens"])
        .max(tokens(&usage["cached_tokens"]))
        .min(input);
    (input, cached, tokens(&usage["output_tokens"]))
}

struct RequestFailure {
    message: String,
    status: u16,
    names_cache_key: bool,
}

impl From<&str> for RequestFailure {
    fn from(message: &str) -> Self {
        Self {
            message: message.to_owned(),
            status: 0,
            names_cache_key: false,
        }
    }
}

pub(super) async fn request(
    url: &str,
    key: &str,
    mut body: Value,
    session: &mut PersistedLlmSession,
    compact: bool,
) -> Result<Value, String> {
    let keyed = !session.session_id.is_empty() && session.cache_key_supported != 0;
    if keyed {
        body["prompt_cache_key"] = json!(session.session_id);
    }
    let mut result = send(url, key, &body, &session.session_id).await;
    if keyed {
        match &result {
            Ok(_) => session.cache_key_supported = 1,
            Err(e)
                if matches!(e.status, 400 | 422)
                    && e.message != OVERFLOW
                    && (e.names_cache_key || session.cache_key_supported == -1) =>
            {
                let named = e.names_cache_key;
                if let Some(obj) = body.as_object_mut() {
                    obj.remove("prompt_cache_key");
                }
                let retry = send(url, key, &body, &session.session_id).await;
                if named || retry.is_ok() {
                    session.cache_key_supported = 0;
                    result = retry;
                }
            }
            _ => {}
        }
    }
    let parsed = result.map_err(|e| {
        if compact && matches!(e.status, 400 | 404 | 405 | 422 | 501) && e.message != OVERFLOW {
            session.compact_supported = 0;
        }
        e.message
    })?;
    let (input, cached, output) = usage(&parsed);
    session.total_input_tokens = session.total_input_tokens.saturating_add(input);
    session.total_cached_tokens = session.total_cached_tokens.saturating_add(cached);
    session.total_output_tokens = session.total_output_tokens.saturating_add(output);
    Ok(parsed)
}

async fn send(
    url: &str,
    key: &str,
    body: &Value,
    session_id: &str,
) -> Result<Value, RequestFailure> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(45))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| "初始化模型客户端失败。")?;
    let mut req = client.post(url).json(body);
    if !session_id.is_empty() {
        req = req
            .header("X-Session-ID", session_id)
            .header("Session_id", session_id)
            .header("X-Session-Affinity", session_id);
    }
    if !key.trim().is_empty() {
        req = req.bearer_auth(key.trim())
    }
    let mut res = req
        .send()
        .await
        .map_err(|_| "调用模型接口失败，请检查服务地址及网络连接。")?;
    let status = res.status();
    let mut data = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(|_| "读取模型响应失败。")? {
        if data.len() + chunk.len() > 8 << 20 {
            return Err("模型响应过大。".into());
        }
        data.extend_from_slice(&chunk);
    }
    if !status.is_success() {
        let detail = String::from_utf8_lossy(&data).to_ascii_lowercase();
        if matches!(status.as_u16(), 400 | 413)
            && [
                "context_length_exceeded",
                "maximum context length",
                "too many tokens",
                "context window",
            ]
            .iter()
            .any(|s| detail.contains(s))
        {
            return Err(OVERFLOW.into());
        }
        let names_cache_key =
            detail.contains("prompt_cache_key") || detail.contains("prompt cache key");
        if !names_cache_key
            && matches!(status.as_u16(), 400 | 422)
            && ["input_image", "image_url", "vision", "image input"]
                .iter()
                .any(|s| detail.contains(s))
        {
            return Err(NO_VISION.into());
        }
        return Err(RequestFailure {
            message: format!("模型接口返回 HTTP {status}。"),
            status: status.as_u16(),
            names_cache_key,
        });
    }
    serde_json::from_slice(&data).map_err(|_| "模型接口返回了无法解析的 JSON。".into())
}
