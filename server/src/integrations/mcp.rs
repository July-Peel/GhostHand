//! Streamable HTTP MCP gateway handler (`/api/mcp`).

use serde_json::{json, Value};

use crate::db::SqliteStore;
use crate::agents::inventory::FREE_CHAT_DEVICE_ID;

pub async fn handle_mcp_jsonrpc(main: &SqliteStore, body: Value) -> Value {
    let id = body.get("id").cloned().unwrap_or(Value::Null);
    let method = body.get("method").and_then(|v| v.as_str()).unwrap_or("");

    match method {
        "initialize" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": "2024-11-05",
                "serverInfo": { "name": "ghosthand-server", "version": env!("CARGO_PKG_VERSION") },
                "capabilities": { "tools": {} }
            }
        }),
        "tools/list" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "tools": [
                    {
                        "name": "devices_list",
                        "description": "列出当前账号下可管理的设备清单及在线状态。",
                        "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
                    }
                ]
            }
        }),
        "tools/call" => {
            let tool_name = body
                .pointer("/params/name")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if tool_name == "devices_list" {
                let devices = main
                    .read(|conn| {
                        let mut stmt = conn.prepare(
                            "SELECT id, name, platform, conn_state FROM devices WHERE id <> ?1 ORDER BY name ASC",
                        )?;
                        let rows = stmt.query_map([FREE_CHAT_DEVICE_ID], |r| {
                            Ok(json!({
                                "id": r.get::<_, String>(0)?,
                                "name": r.get::<_, String>(1)?,
                                "platform": r.get::<_, String>(2)?,
                                "conn_state": r.get::<_, String>(3)?,
                            }))
                        })?;
                        let mut out = Vec::new();
                        for row in rows {
                            out.push(row?);
                        }
                        Ok(out)
                    })
                    .await
                    .unwrap_or_default();
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{ "type": "text", "text": serde_json::to_string(&devices).unwrap_or_default() }]
                    }
                })
            } else {
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32601, "message": format!("unknown tool: {tool_name}") }
                })
            }
        }
        _ => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": format!("method not found: {method}") }
        }),
    }
}
