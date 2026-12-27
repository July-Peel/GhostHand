//! 外部 MCP 41 个规范工具与 6 类设备资源清单的统一构造与解析逻辑（对齐 Go `proto/{mcp,browser_mcp,audio_mcp}.go` 并扩展浏览器/RDP/探针/运维/文件管理工具）。

use serde_json::{json, Value};

use crate::tool_manifest_models::{CanonicalResourceSpec, CanonicalToolOrigin, CanonicalToolSpec};
use crate::tools::*;

/// 外部 MCP 全部 6 类设备资源定义表（对齐 D03 表格）。
pub const CANONICAL_DEVICE_RESOURCES: &[CanonicalResourceSpec] = &[
    CanonicalResourceSpec {
        suffix: "status",
        name: "设备状态（全平台）",
        mime_type: "application/json",
        backing_tool: TOOL_STATUS,
    },
    CanonicalResourceSpec {
        suffix: "audio",
        name: "音频与朗读状态（仅 Windows / Android）",
        mime_type: "application/json",
        backing_tool: TOOL_MUSIC_CONTROL,
    },
    CanonicalResourceSpec {
        suffix: "desktop",
        name: "屏幕画面（仅 Windows / Android）",
        mime_type: "image/jpeg",
        backing_tool: TOOL_OBSERVE,
    },
    CanonicalResourceSpec {
        suffix: "windows",
        name: "当前窗口（仅 Windows）",
        mime_type: "application/json",
        backing_tool: TOOL_WINDOWS,
    },
    CanonicalResourceSpec {
        suffix: "processes",
        name: "当前进程（全平台）",
        mime_type: "application/json",
        backing_tool: TOOL_PROCESSES,
    },
    CanonicalResourceSpec {
        suffix: "clipboard",
        name: "系统剪贴板（仅 Windows / Android）",
        mime_type: "text/plain",
        backing_tool: TOOL_CLIPBOARD,
    },
];

/// 将内部点分工具名转换为外部 MCP 下划线工具名（`human.confirm` 为内部审批专用，不在外部暴露）。
pub fn external_tool_name(internal: &str) -> String {
    internal.replace('.', "_")
}

/// 构造全部 41 个外部 MCP 规范工具清单（6 服务端 + 22 基础设备 + 6 浏览器 + 7 音视频媒体）。
pub fn canonical_external_tools() -> Vec<CanonicalToolSpec> {
    // Go `proto/audio_mcp.go` 的公共选择器：track_id/keyword + 平台曲目身份 + 音质枚举。
    let music_selector = json!({
        "type": "object",
        "properties": {
            "track_id": { "type": "string", "maxLength": 128 },
            "keyword": { "type": "string", "maxLength": 200 },
            "platform": { "type": "string", "maxLength": 40 },
            "song_id": { "type": "string", "maxLength": 128 },
            "title": { "type": "string", "maxLength": 200 },
            "artist": { "type": "string", "maxLength": 200 },
            "quality": { "type": "string", "enum": ["128k", "192k", "320k", "flac", "hires", "atmos", "atmos_plus", "master"], "default": "flac" }
        },
        "required": [],
        "additionalProperties": false
    });

    let mut music_download_schema = music_selector.clone();
    if let Some(props) = music_download_schema["properties"].as_object_mut() {
        props.insert("save_dir".into(), json!({ "type": "string", "maxLength": 512 }));
        props.insert("filename".into(), json!({ "type": "string", "maxLength": 200 }));
        props.insert("include_lyric".into(), json!({ "type": "boolean" }));
        props.insert("overwrite".into(), json!({ "type": "boolean" }));
    }

    let mut music_play_schema = music_selector;
    if let Some(props) = music_play_schema["properties"].as_object_mut() {
        props.insert("path".into(), json!({ "type": "string", "maxLength": 512 }));
        props.insert(
            "show_lyric".into(),
            json!({ "type": "boolean", "default":true }),
        );
        props.insert("save_local".into(), json!({ "type": "boolean" }));
        props.insert("volume_pct".into(), json!({ "type": "integer", "minimum": 0, "maximum": 100 }));
        props.insert(
            "marquee_mode".into(),
            json!({ "type": "string", "enum": ["flash_then_banner", "full", "banner_only", "silent"] }),
        );
    }

    // 浏览器工具与 Go `proto/browser_mcp.go` 逐字段对齐的公共 schema 片段。
    let browser_frame_props = json!({
        "tab_id": { "type": "integer", "minimum": 1 },
        "frame_id": { "type": "integer", "minimum": 0 }
    });
    let browser_target_props = json!({
        "browser": { "type": "string", "enum": ["chrome", "edge"] },
        "tab_id": { "type": "integer", "minimum": 1 },
        "frame_id": { "type": "integer", "minimum": 0 }
    });
    let browser_inspect_props = json!({
        "filter_text": { "type": "string", "maxLength": 200 },
        "include_text": { "type": "boolean" },
        "max_elements": { "type": "integer", "minimum": 1, "maximum": 400 }
    });
    let browser_navigation_props = json!({
        "url": { "type": "string", "maxLength": 4096 },
        "title_contains": { "type": "string", "maxLength": 200 },
        "title_regex": { "type": "string", "maxLength": 120 },
        "url_contains": { "type": "string", "maxLength": 200 },
        "index": { "type": "integer", "minimum": 0 },
        "new_tab": { "type": "boolean" },
        "wait_complete": { "type": "boolean" },
        "timeout_ms": { "type": "integer", "minimum": 1, "maximum": 30000 }
    });
    let browser_action_props = json!({
        "gh_id": { "type": "integer", "minimum": 1 },
        "xpath": { "type": "string", "maxLength": 2048 },
        "selector": { "type": "string", "maxLength": 2048 },
        "text": { "type": "string", "maxLength": 1000 },
        "value": { "type": ["string", "number", "boolean", "array"], "items": { "type": "string" }, "maxItems": 100 },
        "key": { "type": "string", "maxLength": 64 },
        "modifiers": { "type": "array", "items": { "type": "string", "enum": ["Ctrl", "Control", "Alt", "Shift", "Meta", "Cmd"] }, "maxItems": 4 },
        "clear_first": { "type": "boolean" },
        "submit": { "type": "boolean" },
        "state": { "type": "string", "enum": ["appear", "disappear", "text_contains", "complete"] },
        "text_contains": { "type": "string", "maxLength": 1000 },
        "all": { "type": "boolean" },
        "attribute": { "type": "string", "maxLength": 100 },
        "attributes": { "type": "array", "items": { "type": "string", "maxLength": 100 }, "maxItems": 32 },
        "direction": { "type": "string", "enum": ["up", "down", "left", "right"] },
        "distance": { "type": "integer", "minimum": 0, "maximum": 50000 },
        "pages": { "type": "integer", "minimum": 1, "maximum": 20 },
        "name": { "type": "string", "maxLength": 256 },
        "path": { "type": "string", "maxLength": 2048 },
        "http_only": { "type": "boolean" },
        "secure": { "type": "boolean" },
        "same_site": { "type": "string", "enum": ["no_restriction", "lax", "strict", "unspecified"] },
        "expiration_date": { "type": "number", "minimum": 0 }
    });
    let browser_tab_actions = json!(["list", "open", "navigate", "activate", "close", "reload", "back", "forward"]);
    let browser_step_actions = json!([
        "click", "double_click", "right_click", "click_link", "fill", "clear", "press_key", "select", "check", "hover", "focus", "scroll", "scroll_to_view",
        "wait", "switch_frame", "switch_top_frame", "list_frames", "exists", "get_text", "get_html",
        "get_attr", "get_similar", "get_value", "get_select", "get_options", "get_checked", "get_rect",
        "get_parent", "get_children", "get_siblings", "get_title", "get_url", "get_source",
        "cookie_get", "cookie_set", "open", "navigate", "activate", "close", "reload", "back", "forward", "inspect"
    ]);
    let browser_tool_actions = json!([
        "click", "double_click", "right_click", "click_link", "fill", "clear", "press_key", "select", "check", "hover", "focus", "scroll", "scroll_to_view",
        "wait", "switch_frame", "switch_top_frame", "list_frames", "exists", "get_text", "get_html",
        "get_attr", "get_similar", "get_value", "get_select", "get_options", "get_checked", "get_rect",
        "get_parent", "get_children", "get_siblings", "get_title", "get_url", "get_source",
        "cookie_get", "cookie_set", "open", "navigate", "activate", "close", "reload", "back", "forward", "inspect",
        "screenshot_element", "screenshot_tab", "batch"
    ]);
    let merge_props = |groups: &[&Value]| -> Value {
        let mut merged = serde_json::Map::new();
        for group in groups {
            if let Some(map) = group.as_object() {
                for (key, value) in map {
                    merged.insert(key.clone(), value.clone());
                }
            }
        }
        Value::Object(merged)
    };
    let browser_act_props = merge_props(&[
        &browser_frame_props,
        &browser_inspect_props,
        &browser_navigation_props,
        &browser_action_props,
    ]);
    let browser_step_schema = json!({
        "type": "object",
        "properties": merge_props(&[
            &json!({ "action": { "type": "string", "enum": browser_step_actions } }),
            &browser_act_props,
        ]),
        "required": ["action"],
        "additionalProperties": false
    });

    vec![
        // 01-06: 服务端工具
        CanonicalToolSpec {
            internal_name: "devices_list",
            external_name: "devices_list",
            origin: CanonicalToolOrigin::Server,
            description: "[全局] 列出已接入且未吊销的可见设备、平台类型（windows/linux/android）、是否 SSH 托管、在线状态与可用工具；调用设备工具前建议先查此清单确认 device_id 与平台。",
            risk_level: "read_only",
            read_only: true,
            addressed: false,
            base_schema: json!({ "type": "object", "properties": {}, "additionalProperties": false }),
        },
        CanonicalToolSpec {
            internal_name: TOOL_SSH_CONNECT,
            external_name: "ssh_connect",
            origin: CanonicalToolOrigin::Server,
            description: "[仅 SSH 设备] 为已配置且经管理员授权的 SSH 受管设备建立连接会话（Agent 直连设备无需调用）。",
            risk_level: "system",
            read_only: false,
            addressed: true,
            base_schema: json!({ "type": "object", "properties": {}, "additionalProperties": false }),
        },
        CanonicalToolSpec {
            internal_name: TOOL_SSH_DISCONNECT,
            external_name: "ssh_disconnect",
            origin: CanonicalToolOrigin::Server,
            description: "[仅 SSH 设备] 断开指定 SSH 受管设备的连接会话并释放关联终端资源。",
            risk_level: "system",
            read_only: false,
            addressed: true,
            base_schema: json!({ "type": "object", "properties": {}, "additionalProperties": false }),
        },
        CanonicalToolSpec {
            internal_name: TOOL_DESKTOP_RDP,
            external_name: "desktop_rdp",
            origin: CanonicalToolOrigin::Server,
            description: "[仅 Windows Agent] 对 Windows 节点执行 RDP 远程桌面预检（preflight）、自动解锁（unlock，激活锁屏桌面供 UI/窗口/Chrome 操作）或锁屏（lock）；不支持 Linux/Android/SSH。",
            risk_level: "system",
            read_only: false,
            addressed: true,
            base_schema: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["preflight", "unlock", "lock"] }
                },
                "required": ["action"],
                "additionalProperties": false
            }),
        },
        CanonicalToolSpec {
            internal_name: TOOL_PROBE_METRICS,
            external_name: "probe_metrics",
            origin: CanonicalToolOrigin::Server,
            description: "[仅 Agent 设备：Windows / Linux / Android（不含 SSH）] 查询设备实时与历史主机监控指标（CPU/内存/磁盘/网速）及多目标 TCPing 延迟/丢包/抖动探针数据。",
            risk_level: "read_only",
            read_only: true,
            addressed: true,
            base_schema: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["overview", "host_history", "tcping_series"] },
                    "from": { "type": "integer", "minimum": 0 },
                    "to": { "type": "integer", "minimum": 1 },
                    "step": { "type": "string", "enum": ["auto", "raw", "1m", "1h"] }
                },
                "required": [],
                "additionalProperties": false
            }),
        },
        CanonicalToolSpec {
            internal_name: TOOL_DEVICE_OPS,
            external_name: "device_ops",
            origin: CanonicalToolOrigin::Server,
            description: "[仅 Agent 设备：Windows / Linux / Android（不含 SSH）] 查询连接与运维历史（history），或下发运维指令：collect_logs/restart_agent（Windows/Linux/Android 通用）、restart_helper（仅 Windows/Android）、reboot/wake/screen_off（仅 Android）。",
            risk_level: "system",
            read_only: false,
            addressed: true,
            base_schema: json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["history", "collect_logs", "restart_helper", "restart_agent", "reboot", "wake", "screen_off"]
                    },
                    "hours": { "type": "integer", "minimum": 1, "maximum": 168 }
                },
                "required": ["action"],
                "additionalProperties": false
            }),
        },
        // 07-28: 基础设备工具 (22 项)
        CanonicalToolSpec {
            internal_name: TOOL_STATUS,
            external_name: "device_get_status",
            origin: CanonicalToolOrigin::Device,
            description: "[全平台：Windows / Linux / Android / SSH] 读取设备实时或最近上报的状态、系统版本、电量、桌面锁屏状态与会话信息。",
            risk_level: "read_only",
            read_only: true,
            addressed: true,
            base_schema: json!({
                "type": "object",
                "properties": {
                    "include_disks": { "type": "boolean" },
                    "include_network": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
        },
        CanonicalToolSpec {
            internal_name: TOOL_INSPECT,
            external_name: "ui_inspect",
            origin: CanonicalToolOrigin::Device,
            description: "[仅 Windows / Android（不含 Linux/SSH）] 【界面操作首选】检查当前可见界面控件树，返回 element_id、文本、坐标与状态属性；查看界面或执行点击、输入前应优先调用，无需先截图。",
            risk_level: "read_only",
            read_only: true,
            addressed: true,
            base_schema: json!({
                "type": "object",
                "properties": {
                    "max_depth": { "type": "integer", "minimum": 1, "maximum": 12 },
                    "interactive_only": { "type": "boolean" },
                    "window_id": { "type": "string", "maxLength": 24 },
                    "filter_text": { "type": "string", "maxLength": 120 }
                },
                "required": [],
                "additionalProperties": false
            }),
        },
        CanonicalToolSpec {
            internal_name: TOOL_OBSERVE,
            external_name: "screen_observe",
            origin: CanonicalToolOrigin::Device,
            description: "[仅 Windows / Android（不含 Linux/SSH）] 【视觉兜底】截取当前画面用于视觉观察。仅在 ui_inspect 控件树无法识别目标（如图片、游戏、自绘画面）或用户明确要求看画面时调用，不要作为界面操作的第一步。",
            risk_level: "read_only",
            read_only: true,
            addressed: true,
            base_schema: json!({
                "type": "object",
                "properties": {
                    "annotate": { "type": "boolean" },
                    "window_only": { "type": "boolean" },
                    "window_id": { "type": "string", "maxLength": 24 },
                    "monitor": { "type": "integer", "minimum": 0, "maximum": 31 }
                },
                "required": [],
                "additionalProperties": false
            }),
        },
        CanonicalToolSpec {
            internal_name: TOOL_CLICK,
            external_name: "ui_click",
            origin: CanonicalToolOrigin::Device,
            description: "[仅 Windows / Android（不含 Linux/SSH）] 在已授权桌面或移动界面执行点击交互；优先传入 ui_inspect 返回的 element_id，其次再使用坐标。",
            risk_level: "interactive",
            read_only: false,
            addressed: true,
            base_schema: json!({
                "type": "object",
                "properties": {
                    "element_id": { "type": "integer", "minimum": 1, "maximum": 2147483647 },
                    "x": { "type": "integer", "minimum": -32768, "maximum": 32767 },
                    "y": { "type": "integer", "minimum": -32768, "maximum": 32767 },
                    "button": { "type": "string", "enum": ["left", "right", "middle"] },
                    "double": { "type": "boolean" },
                    "hover_only": { "type": "boolean" },
                    "modifiers": { "type": "array", "items": { "type": "string", "enum": ["Ctrl", "Control", "Alt", "Shift", "Win", "LWin", "RWin"] }, "maxItems": 4 }
                },
                "required": [],
                "additionalProperties": false
            }),
        },
        CanonicalToolSpec {
            internal_name: TOOL_INPUT,
            external_name: "ui_input_text",
            origin: CanonicalToolOrigin::Device,
            description: "[仅 Windows / Android（不含 Linux/SSH）] 向当前授权焦点控件或指定 element_id 输入文本；优先结合 ui_inspect 返回的 element_id 定位输入框。",
            risk_level: "interactive",
            read_only: false,
            addressed: true,
            base_schema: json!({
                "type": "object",
                "properties": {
                    "element_id": { "type": "integer", "minimum": 1, "maximum": 2147483647 },
                    "text": { "type": "string", "maxLength": 20000 },
                    "mode": { "type": "string", "enum": ["auto", "paste", "type"] },
                    "clear_first": { "type": "boolean" },
                    "submit": { "type": "boolean" }
                },
                "required": ["text"],
                "additionalProperties": false
            }),
        },
        CanonicalToolSpec {
            internal_name: TOOL_KEY,
            external_name: "ui_press_key",
            origin: CanonicalToolOrigin::Device,
            description: "[仅 Windows / Android（不含 Linux/SSH）] 发送按键或快捷键组合（Windows 支持组合键；Android 支持 back/home/recents 等系统键）。",
            risk_level: "interactive",
            read_only: false,
            addressed: true,
            base_schema: json!({
                "type": "object",
                "properties": {
                    "keys": { "type": "array", "items": { "type": "string", "maxLength": 24 }, "minItems": 1, "maxItems": 5 },
                    "repeat": { "type": "integer", "minimum": 1, "maximum": 50 }
                },
                "required": ["keys"],
                "additionalProperties": false
            }),
        },
        CanonicalToolSpec {
            internal_name: TOOL_SCROLL,
            external_name: "ui_scroll_swipe",
            origin: CanonicalToolOrigin::Device,
            description: "[仅 Windows / Android（不含 Linux/SSH）] 在授权桌面或移动界面上执行滚动或滑动操作。",
            risk_level: "interactive",
            read_only: false,
            addressed: true,
            base_schema: json!({
                "type": "object",
                "properties": {
                    "direction": { "type": "string", "enum": ["up", "down", "left", "right"] },
                    "distance": { "type": "integer", "minimum": 1, "maximum": 5000 },
                    "x": { "type": "integer", "minimum": -32768, "maximum": 32767 },
                    "y": { "type": "integer", "minimum": -32768, "maximum": 32767 },
                    "from_xy": { "type": "array", "items": { "type": "integer" }, "minItems": 2, "maxItems": 2 },
                    "to_xy": { "type": "array", "items": { "type": "integer" }, "minItems": 2, "maxItems": 2 }
                },
                "required": [],
                "additionalProperties": false
            }),
        },
        CanonicalToolSpec {
            internal_name: TOOL_LAUNCH,
            external_name: "app_launch",
            origin: CanonicalToolOrigin::Device,
            description: "[仅 Windows / Android（不含 Linux/SSH）] 启动用户允许的本地应用（Windows 支持程序名/路径；Android 支持包名/应用名）。",
            risk_level: "interactive",
            read_only: false,
            addressed: true,
            base_schema: json!({
                "type": "object",
                "properties": {
                    "name_or_path": { "type": "string", "maxLength": 512 },
                    "args": { "type": "string", "maxLength": 2000 },
                    "cwd": { "type": "string", "maxLength": 512 },
                    "run_as_admin": { "type": "boolean" }
                },
                "required": ["name_or_path"],
                "additionalProperties": false
            }),
        },
        CanonicalToolSpec {
            internal_name: TOOL_PROCESSES,
            external_name: "process_list",
            origin: CanonicalToolOrigin::Device,
            description: "[全平台：Windows / Linux / Android / SSH] 按允许范围分页列出设备进程摘要（支持过滤与排序）。",
            risk_level: "read_only",
            read_only: true,
            addressed: true,
            base_schema: json!({
                "type": "object",
                "properties": {
                    "filter": { "type": "string", "maxLength": 120 },
                    "sort_by": { "type": "string", "enum": ["memory", "cpu", "pid", "name"] },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 300 }
                },
                "required": [],
                "additionalProperties": false
            }),
        },
        CanonicalToolSpec {
            internal_name: TOOL_PROCESS_MANAGE,
            external_name: "process_manage",
            origin: CanonicalToolOrigin::Device,
            description: "[全平台：Windows / Linux / Android / SSH] 在明确审批后结束进程（kill/kill_tree）或管理系统服务（service_*）。",
            risk_level: "system",
            read_only: false,
            addressed: true,
            base_schema: json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": [
                            "kill", "kill_tree",
                            "service_status", "service_start", "service_stop", "service_restart"
                        ]
                    },
                    "pid": { "type": "integer", "minimum": 1 },
                    "name": { "type": "string", "maxLength": 256 }
                },
                "required": ["action"],
                "additionalProperties": false
            }),
        },
        CanonicalToolSpec {
            internal_name: TOOL_WINDOWS,
            external_name: "window_list",
            origin: CanonicalToolOrigin::Device,
            description: "[仅 Windows Agent] 列出当前授权桌面会话中的可见窗口（需桌面已解锁且 Helper 就绪）；不支持 Linux/Android/SSH。",
            risk_level: "read_only",
            read_only: true,
            addressed: true,
            base_schema: json!({
                "type": "object",
                "properties": {
                    "filter": { "type": "string", "maxLength": 120 },
                    "include_minimized": { "type": "boolean" }
                },
                "required": [],
                "additionalProperties": false
            }),
        },
        CanonicalToolSpec {
            internal_name: TOOL_WINDOW_CONTROL,
            external_name: "window_control",
            origin: CanonicalToolOrigin::Device,
            description: "[仅 Windows Agent] 对当前授权桌面会话内指定窗口执行聚焦、最小化、最大化、还原、移动缩放或关闭控制；不支持 Linux/Android/SSH。",
            risk_level: "interactive",
            read_only: false,
            addressed: true,
            base_schema: json!({
                "type": "object",
                "properties": {
                    "window_id": { "type": "string", "maxLength": 24 },
                    "title_contains": { "type": "string", "maxLength": 120 },
                    "process_name": { "type": "string", "maxLength": 120 },
                    "action": { "type": "string", "enum": ["focus", "minimize", "maximize", "restore", "close", "move_resize"] },
                    "bounds": { "type": "array", "items": { "type": "integer" }, "minItems": 4, "maxItems": 4 }
                },
                "required": ["action"],
                "additionalProperties": false
            }),
        },
        CanonicalToolSpec {
            internal_name: TOOL_WAIT,
            external_name: "ui_wait_for",
            origin: CanonicalToolOrigin::Device,
            description: "[仅 Windows / Android（不含 Linux/SSH）] 有超时上限地等待指定窗口、控件或文本状态出现/消失。",
            risk_level: "read_only",
            read_only: true,
            addressed: true,
            base_schema: json!({
                "type": "object",
                "properties": {
                    "window_title_contains": { "type": "string", "maxLength": 120 },
                    "text_contains": { "type": "string", "maxLength": 120 },
                    "role": { "type": "string", "maxLength": 64 },
                    "state": { "type": "string", "enum": ["appear", "disappear"] },
                    "timeout_ms": { "type": "integer", "minimum": 500, "maximum": 30000 }
                },
                "required": [],
                "additionalProperties": false
            }),
        },
        CanonicalToolSpec {
            internal_name: TOOL_SHELL_EXEC,
            external_name: "shell_exec",
            origin: CanonicalToolOrigin::Device,
            description: "[全平台：Windows / Linux / Android / SSH] 在受管策略与明确授权下执行单次受限命令（Windows 支持 powershell/pwsh/cmd 及 run_as；Linux/SSH 支持 sh/bash/ash；Android 支持 sh）。",
            risk_level: "system",
            read_only: false,
            addressed: true,
            base_schema: json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string", "maxLength": 32000 },
                    "shell": { "type": "string", "enum": ["powershell", "pwsh", "cmd", "sh", "bash", "ash"] },
                    "cwd": { "type": "string", "maxLength": 512 },
                    "timeout_sec": { "type": "integer", "minimum": 1, "maximum": 600 },
                    "run_as": { "type": "string", "enum": ["admin", "system"] }
                },
                "required": ["command"],
                "additionalProperties": false
            }),
        },
        CanonicalToolSpec {
            internal_name: TOOL_SCRIPT_RUN,
            external_name: "script_run",
            origin: CanonicalToolOrigin::Device,
            description: "[全平台：Windows / Linux / Android / SSH] 在受管策略与审批后运行脚本（Windows 支持 powershell/pwsh/cmd/python；Linux/SSH/Android 支持 sh/ash/bash/python）。",
            risk_level: "system",
            read_only: false,
            addressed: true,
            base_schema: json!({
                "type": "object",
                "properties": {
                    "content": { "type": "string", "maxLength": 100000 },
                    "path": { "type": "string", "maxLength": 512 },
                    "interpreter": { "type": "string", "enum": ["powershell", "pwsh", "cmd", "sh", "bash", "ash", "python", "python3", "auto"] },
                    "args": { "type": "array", "items": { "type": "string", "maxLength": 1000 }, "maxItems": 64 },
                    "cwd": { "type": "string", "maxLength": 512 },
                    "keep_file": { "type": "boolean" },
                    "timeout_sec": { "type": "integer", "minimum": 1, "maximum": 600 }
                },
                "required": [],
                "additionalProperties": false
            }),
        },
        CanonicalToolSpec {
            internal_name: TOOL_TERMINAL_OPEN,
            external_name: "terminal_open",
            origin: CanonicalToolOrigin::Device,
            description: "[仅 Windows Agent] 在授权用户桌面会话中打开可见本地终端窗口（PowerShell/CMD/Windows Terminal）；不支持 Linux/Android/SSH。",
            risk_level: "interactive",
            read_only: false,
            addressed: true,
            base_schema: json!({
                "type": "object",
                "properties": {
                    "shell": { "type": "string", "enum": ["powershell", "pwsh", "wt", "cmd"] },
                    "command": { "type": "string", "maxLength": 8000 },
                    "cwd": { "type": "string", "maxLength": 512 },
                    "title": { "type": "string", "maxLength": 120 }
                },
                "required": [],
                "additionalProperties": false
            }),
        },
        CanonicalToolSpec {
            internal_name: TOOL_FS_LIST,
            external_name: "fs_list",
            origin: CanonicalToolOrigin::Device,
            description: "[全平台：Windows / Linux / Android / SSH] 列出授权目录下的文件与子目录（支持通配符过滤与递归，受条数与符号链接边界限制）。",
            risk_level: "read_only",
            read_only: true,
            addressed: true,
            base_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "maxLength": 512 },
                    "pattern": { "type": "string", "maxLength": 120 },
                    "recursive": { "type": "boolean" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 500 }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
        },
        CanonicalToolSpec {
            internal_name: TOOL_FS_READ,
            external_name: "fs_read",
            origin: CanonicalToolOrigin::Device,
            description: "[全平台：Windows / Linux / Android / SSH] 按行区间分段读取授权范围内的文本文件。",
            risk_level: "read_only",
            read_only: true,
            addressed: true,
            base_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "maxLength": 512 },
                    "offset_line": { "type": "integer", "minimum": 1 },
                    "max_lines": { "type": "integer", "minimum": 1, "maximum": 2000 }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
        },
        CanonicalToolSpec {
            internal_name: TOOL_FS_WRITE,
            external_name: "fs_write",
            origin: CanonicalToolOrigin::Device,
            description: "[全平台：Windows / Linux / Android / SSH] 在明确路径审批下向授权目录覆盖或追加写入文本文件，失败保留原文件。",
            risk_level: "system",
            read_only: false,
            addressed: true,
            base_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "maxLength": 512 },
                    "content": { "type": "string", "maxLength": 100000 },
                    "mode": { "type": "string", "enum": ["overwrite", "append"] }
                },
                "required": ["path", "content"],
                "additionalProperties": false
            }),
        },
        CanonicalToolSpec {
            internal_name: TOOL_FS_MANAGE,
            external_name: "fs_manage",
            origin: CanonicalToolOrigin::Device,
            description: "[全平台：Windows / Linux / Android / SSH] 文件与目录管理：查询元信息（stat）、按名/内容搜索（search）、创建目录（mkdir）、移动/重命名（move）、复制（copy）或删除（delete）。",
            risk_level: "system",
            read_only: false,
            addressed: true,
            base_schema: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["stat", "mkdir", "move", "copy", "delete", "search"] },
                    "path": { "type": "string", "maxLength": 512 },
                    "target_path": { "type": "string", "maxLength": 512 },
                    "pattern": { "type": "string", "maxLength": 128 },
                    "contains": { "type": "string", "maxLength": 200 },
                    "recursive": { "type": "boolean" },
                    "overwrite": { "type": "boolean" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200 }
                },
                "required": ["action", "path"],
                "additionalProperties": false
            }),
        },
        CanonicalToolSpec {
            internal_name: TOOL_CLIPBOARD,
            external_name: "clipboard_manage",
            origin: CanonicalToolOrigin::Device,
            description: "[仅 Windows / Android（不含 Linux/SSH）] 经本次明确授权后读取、写入或清空当前会话系统剪贴板。",
            risk_level: "interactive",
            read_only: false,
            addressed: true,
            base_schema: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["get", "set", "clear"] },
                    "text": { "type": "string", "maxLength": 100000 }
                },
                "required": ["action"],
                "additionalProperties": false
            }),
        },
        CanonicalToolSpec {
            internal_name: TOOL_POWER_SCREEN,
            external_name: "device_power_screen",
            origin: CanonicalToolOrigin::Device,
            description: "[仅 Windows / Android（不含 Linux/SSH）] 按平台策略控制屏幕唤醒（wake）、常亮（keep_awake）、熄屏（screen_off）或锁定（lock_workstation）。",
            risk_level: "system",
            read_only: false,
            addressed: true,
            base_schema: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["wake", "keep_awake", "screen_off", "lock_workstation"] },
                    "duration_sec": { "type": "integer", "minimum": 1, "maximum": 86400 }
                },
                "required": ["action"],
                "additionalProperties": false
            }),
        },
        // 29-34: 浏览器扩展工具 (6 项，仅 Windows Agent + Chrome/Edge 插件)
        CanonicalToolSpec {
            internal_name: TOOL_BROWSER_EXT_MANAGE,
            external_name: "browser_ext_manage",
            origin: CanonicalToolOrigin::Browser,
            description: "[仅 Windows Agent] 检查、安装或卸载 Chrome/Edge 的 GhostHand Browser Bridge 扩展；不支持 Linux/Android/SSH。",
            risk_level: "interactive",
            read_only: false,
            addressed: true,
            base_schema: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["status", "install", "uninstall"] },
                    "browser": { "type": "string", "enum": ["chrome", "edge"] }
                },
                "required": ["action"],
                "additionalProperties": false
            }),
        },
        CanonicalToolSpec {
            internal_name: TOOL_BROWSER_TABS,
            external_name: "browser_tabs",
            origin: CanonicalToolOrigin::Browser,
            description: "[仅 Windows Agent · Chrome/Edge 插件] 列出、打开、切换、刷新、前进/后退或关闭浏览器标签页（浏览器未开时自动拉起用户浏览器等待插件连接）；不支持 Linux/Android/SSH。",
            risk_level: "interactive",
            read_only: false,
            addressed: true,
            base_schema: json!({
                "type": "object",
                "properties": merge_props(&[
                    &json!({ "action": { "type": "string", "enum": browser_tab_actions } }),
                    &browser_target_props,
                    &browser_navigation_props,
                ]),
                "required": ["action"],
                "additionalProperties": false
            }),
        },
        CanonicalToolSpec {
            internal_name: TOOL_BROWSER_INSPECT,
            external_name: "browser_inspect",
            origin: CanonicalToolOrigin::Browser,
            description: "[仅 Windows Agent · Chrome/Edge 插件] 零截图扫描当前网页及所有 iframe 的可交互控件结构，返回 gh_id、frame_id、xpath 与文本摘要（脱敏密码）；不支持 Linux/Android/SSH。",
            risk_level: "read_only",
            read_only: true,
            addressed: true,
            base_schema: json!({
                "type": "object",
                "properties": merge_props(&[&browser_target_props, &browser_inspect_props]),
                "required": [],
                "additionalProperties": false
            }),
        },
        CanonicalToolSpec {
            internal_name: TOOL_BROWSER_READ,
            external_name: "browser_read",
            origin: CanonicalToolOrigin::Browser,
            description: "[仅 Windows Agent · Chrome/Edge 插件] 智能读取网页纯净 Markdown 正文（支持分页）、链接清单、HTML 表格、标题大纲或页面元信息（含当前选中文本）；不支持 Linux/Android/SSH。",
            risk_level: "read_only",
            read_only: true,
            addressed: true,
            base_schema: json!({
                "type": "object",
                "properties": merge_props(&[
                    &browser_target_props,
                    &json!({
                        "mode": { "type": "string", "enum": ["article", "links", "tables", "headings", "meta"] },
                        "selector": { "type": "string", "maxLength": 2048 },
                        "xpath": { "type": "string", "maxLength": 2048 },
                        "filter_text": { "type": "string", "maxLength": 200 },
                        "offset": { "type": "integer", "minimum": 0, "maximum": 500000 },
                        "max_chars": { "type": "integer", "minimum": 200, "maximum": 40000 },
                        "max_items": { "type": "integer", "minimum": 1, "maximum": 300 }
                    }),
                ]),
                "required": [],
                "additionalProperties": false
            }),
        },
        CanonicalToolSpec {
            internal_name: TOOL_BROWSER_ACT,
            external_name: "browser_act",
            origin: CanonicalToolOrigin::Browser,
            description: "[仅 Windows Agent · Chrome/Edge 插件] 在网页或 iframe 内执行点击、双击、右键、填表、清空、按键、下拉选择、勾选、滚屏、等待、切入 iframe、Cookie 读写、截图及 batch 多步批处理；不支持 Linux/Android/SSH。",
            risk_level: "interactive",
            read_only: false,
            addressed: true,
            base_schema: json!({
                "type": "object",
                "properties": merge_props(&[
                    &json!({
                        "action": { "type": "string", "enum": browser_tool_actions },
                        "browser": { "type": "string", "enum": ["chrome", "edge"] },
                        "steps": { "type": "array", "minItems": 1, "maxItems": 32, "items": browser_step_schema },
                    }),
                    &browser_act_props,
                ]),
                "required": ["action"],
                "additionalProperties": false
            }),
        },
        CanonicalToolSpec {
            internal_name: TOOL_BROWSER_EVAL,
            external_name: "browser_eval",
            origin: CanonicalToolOrigin::Browser,
            description: "[仅 Windows Agent · Chrome/Edge 插件] 在指定标签页或 iframe 的页面主上下文（MAIN world）执行动态 JavaScript 并返回 JSON 结果（需审批）；不支持 Linux/Android/SSH。",
            risk_level: "interactive",
            read_only: false,
            addressed: true,
            base_schema: json!({
                "type": "object",
                "properties": merge_props(&[
                    &browser_target_props,
                    &json!({
                        "script": { "type": "string", "minLength": 1, "maxLength": 64000 },
                        "args": { "type": "array", "maxItems": 64 },
                    }),
                ]),
                "required": ["script"],
                "additionalProperties": false
            }),
        },
        // 35-41: 音乐与 TTS 媒体工具 (7 项，仅 Windows / Android)
        CanonicalToolSpec {
            internal_name: TOOL_MUSIC_SEARCH,
            external_name: "music_search",
            origin: CanonicalToolOrigin::Audio,
            description: "[仅 Windows / Android（不含 Linux/SSH）] 跨五大音乐平台搜索歌曲并返回稳定 track_id 与音质候选。",
            risk_level: "read_only",
            read_only: true,
            addressed: true,
            base_schema: json!({
                "type": "object",
                "properties": {
                    "keyword": { "type": "string", "minLength": 1, "maxLength": 200 },
                    "platform": { "type": "string", "maxLength": 40, "default": "all" },
                    "page": { "type": "integer", "minimum": 1, "maximum": 20, "default": 1 },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 30, "default": 10 }
                },
                "required": ["keyword"],
                "additionalProperties": false
            }),
        },
        CanonicalToolSpec {
            internal_name: TOOL_MUSIC_DOWNLOAD,
            external_name: "music_download",
            origin: CanonicalToolOrigin::Audio,
            description: "[仅 Windows / Android（不含 Linux/SSH）] 下载完整音频及可选歌词文件到设备授权音乐目录。",
            risk_level: "interactive",
            read_only: false,
            addressed: true,
            base_schema: music_download_schema,
        },
        CanonicalToolSpec {
            internal_name: TOOL_MUSIC_PLAY,
            external_name: "music_play",
            origin: CanonicalToolOrigin::Audio,
            description: "[仅 Windows / Android（不含 Linux/SSH）] 通过 track_id、关键词、平台曲目身份或本地授权路径在设备上播放音乐。",
            risk_level: "interactive",
            read_only: false,
            addressed: true,
            base_schema: music_play_schema,
        },
        CanonicalToolSpec {
            internal_name: TOOL_MUSIC_CONTROL,
            external_name: "music_control",
            origin: CanonicalToolOrigin::Audio,
            description: "[仅 Windows / Android（不含 Linux/SSH）] 查询音乐播放状态或控制暂停、继续、停止、跳转、音量与跑马灯模式。",
            risk_level: "interactive",
            read_only: false,
            addressed: true,
            base_schema: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["status", "pause", "resume", "stop", "seek", "volume", "marquee"] },
                    "position_ms": { "type": "integer", "minimum": 0, "maximum": 86400000 },
                    "volume_pct": { "type": "integer", "minimum": 0, "maximum": 100 },
                    "marquee_mode": { "type": "string", "enum": ["flash_then_banner", "full", "banner_only", "silent"] }
                },
                "required": ["action"],
                "additionalProperties": false
            }),
        },
        CanonicalToolSpec {
            internal_name: TOOL_TTS_SPEAK,
            external_name: "tts_speak",
            origin: CanonicalToolOrigin::Audio,
            description: "[仅 Windows / Android（不含 Linux/SSH）] 在目标设备上合成并朗读文本（支持语速、音调、字幕模式与保存音频）。",
            risk_level: "interactive",
            read_only: false,
            addressed: true,
            base_schema: json!({
                "type": "object",
                "properties": {
                    "text": { "type": "string", "maxLength": 50000 },
                    "file_path": { "type": "string", "maxLength": 512 },
                    "from_clipboard": { "type": "boolean" },
                    "title": { "type": "string", "maxLength": 120 },
                    "voice": { "type": "string", "maxLength": 80 },
                    "rate": { "type": "string", "maxLength": 16 },
                    "pitch": { "type": "string", "maxLength": 16 },
                    "style_preset": { "type": "string", "enum": ["default", "poetry", "document", "news"] },
                    "clean_markdown": { "type": "boolean", "default": true },
                    "music_policy": { "type": "string", "enum": ["pause", "duck", "keep"] },
                    "save_audio_path": { "type": "string", "maxLength": 512 },
                    "volume_pct": { "type": "integer", "minimum": 0, "maximum": 100 },
                    "marquee_mode": { "type": "string", "enum": ["flash_then_banner", "full", "banner_only", "silent"] }
                },
                "required": [],
                "additionalProperties": false
            }),
        },
        CanonicalToolSpec {
            internal_name: TOOL_TTS_CONTROL,
            external_name: "tts_control",
            origin: CanonicalToolOrigin::Audio,
            description: "[仅 Windows / Android（不含 Linux/SSH）] 查询朗读状态或控制暂停、继续、停止、段内跳转、前后段、音量与字幕模式。",
            risk_level: "interactive",
            read_only: false,
            addressed: true,
            base_schema: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["status", "pause", "resume", "stop", "seek", "next_chunk", "prev_chunk", "volume", "marquee"] },
                    "position_ms": { "type": "integer", "minimum": 0, "maximum": 86400000 },
                    "volume_pct": { "type": "integer", "minimum": 0, "maximum": 100 },
                    "marquee_mode": { "type": "string", "enum": ["flash_then_banner", "full", "banner_only", "silent"] }
                },
                "required": ["action"],
                "additionalProperties": false
            }),
        },
        CanonicalToolSpec {
            internal_name: TOOL_TTS_VOICES,
            external_name: "tts_voices",
            origin: CanonicalToolOrigin::Audio,
            description: "[仅 Windows / Android（不含 Linux/SSH）] 读取设备生效的默认语音配置及按语言过滤的可用 TTS 语音列表。",
            risk_level: "read_only",
            read_only: true,
            addressed: true,
            base_schema: json!({
                "type": "object",
                "properties": {
                    "locale": { "type": "string", "maxLength": 24, "default": "zh-CN" }
                },
                "required": [],
                "additionalProperties": false
            }),
        },
    ]
}

/// 按外部下划线工具名查找对应的规范工具定义。
pub fn find_canonical_tool_by_external(ext_name: &str) -> Option<CanonicalToolSpec> {
    canonical_external_tools()
        .into_iter()
        .find(|spec| spec.external_name == ext_name)
}

/// 生成外部 MCP `tools/list` 所需的工具 JSON，并根据是否绑定单设备注入可选或必填 `device_id` 字段。
pub fn build_addressed_tool_json(spec: &CanonicalToolSpec, require_device: bool) -> Value {
    let mut schema = spec.base_schema.clone();
    if spec.addressed {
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
                        "description": "设备 ID 或唯一设备名称"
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
    }
    json!({
        "name": spec.external_name,
        "description": spec.description,
        "inputSchema": schema,
        "annotations": {
            "readOnlyHint": spec.read_only
        }
    })
}

/// 解析绑定式（`ghosthand://device/<suffix>`）或模板式（`ghosthand://device/<target>/<suffix>`）资源 URI。
pub fn parse_device_resource_uri(
    uri: &str,
    bound_device: &str,
) -> Result<(String, &'static CanonicalResourceSpec), &'static str> {
    let rest = uri
        .strip_prefix("ghosthand://device/")
        .ok_or("资源不可用。")?;
    if let Some((target, suffix)) = rest.split_once('/') {
        if target.is_empty()
            || target.contains(['/', '?', '#', '%'])
            || suffix.contains(['/', '?', '#', '%'])
        {
            return Err("无效的设备标识或资源路径。");
        }
        let spec = CANONICAL_DEVICE_RESOURCES
            .iter()
            .find(|r| r.suffix == suffix)
            .ok_or("资源不可用。")?;
        Ok((target.to_owned(), spec))
    } else {
        if bound_device.is_empty() {
            return Err("未绑定设备时必须通过 ghosthand://device/{device_id}/<资源> 指定设备。");
        }
        let spec = CANONICAL_DEVICE_RESOURCES
            .iter()
            .find(|r| r.suffix == rest)
            .ok_or("资源不可用。")?;
        Ok((bound_device.to_owned(), spec))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    /// 校验外部 MCP 规范清单严格包含 41 个不重名工具（不含内部 `human.confirm`）与 6 类资源。
    #[test]
    fn canonical_manifest_has_exact_41_tools_and_6_resources() {
        let tools = canonical_external_tools();
        assert_eq!(tools.len(), 41);

        let mut ext_names = HashSet::new();
        let mut int_names = HashSet::new();
        for tool in &tools {
            assert_ne!(tool.internal_name, TOOL_CONFIRM);
            assert_eq!(external_tool_name(tool.internal_name), tool.external_name);
            assert!(
                tool.description.starts_with('['),
                "tool {} description should start with a platform tag",
                tool.external_name
            );
            assert!(ext_names.insert(tool.external_name), "duplicate external tool {}", tool.external_name);
            assert!(int_names.insert(tool.internal_name), "duplicate internal tool {}", tool.internal_name);
        }

        assert_eq!(CANONICAL_DEVICE_RESOURCES.len(), 6);
        let (dev, spec) =
            parse_device_resource_uri("ghosthand://device/DEV123/audio", "").unwrap();
        assert_eq!(dev, "DEV123");
        assert_eq!(spec.mime_type, "application/json");
        let (dev2, spec2) =
            parse_device_resource_uri("ghosthand://device/clipboard", "DEV_BOUND").unwrap();
        assert_eq!(dev2, "DEV_BOUND");
        assert_eq!(spec2.mime_type, "text/plain");
    }
}
