//! Go 1.0 `proto.ValidateTool` / `proto.ValidateBrowserTool` 的逐条等价移植：
//! 基础 21 工具与 5 浏览器工具的字段白名单、类型、边界与组合语义校验（D018）。

use serde_json::Value;

use crate::tools::*;

/// Go `proto.ErrToolArguments` 的对外错误文案（保持与 1.0 完全一致）。
pub const ERR_TOOL_ARGUMENTS: &str = "工具参数无效";

/// 判断是否为 6 个浏览器桥接工具之一（对齐 Go `IsBrowserTool` 并包含 `browser.read`）。
pub fn is_browser_tool(name: &str) -> bool {
    matches!(
        name,
        TOOL_BROWSER_EXT_MANAGE
            | TOOL_BROWSER_TABS
            | TOOL_BROWSER_INSPECT
            | TOOL_BROWSER_READ
            | TOOL_BROWSER_ACT
            | TOOL_BROWSER_EVAL
    )
}

/// 判断是否为 7 个音乐/TTS 工具之一（对齐 Go `IsAudioTool`）。
pub fn is_audio_tool_name(name: &str) -> bool {
    matches!(
        name,
        TOOL_MUSIC_SEARCH
            | TOOL_MUSIC_PLAY
            | TOOL_MUSIC_DOWNLOAD
            | TOOL_MUSIC_CONTROL
            | TOOL_TTS_SPEAK
            | TOOL_TTS_CONTROL
            | TOOL_TTS_VOICES
    )
}

fn chars_len(value: &str) -> usize {
    value.chars().count()
}

fn no_nul(value: &str) -> bool {
    !value.contains('\0')
}

fn no_path_breaks(value: &str) -> bool {
    !value.contains(['\r', '\n', '\0'])
}

fn opt_str<'a>(fields: &'a serde_json::Map<String, Value>, key: &str) -> Result<&'a str, String> {
    match fields.get(key) {
        None => Ok(""),
        Some(Value::String(text)) => Ok(text.as_str()),
        Some(_) => Err(ERR_TOOL_ARGUMENTS.into()),
    }
}

fn opt_i64(fields: &serde_json::Map<String, Value>, key: &str) -> Result<Option<i64>, String> {
    match fields.get(key) {
        None => Ok(None),
        Some(Value::Number(num)) => num
            .as_i64()
            .map(Some)
            .ok_or_else(|| ERR_TOOL_ARGUMENTS.into()),
        Some(_) => Err(ERR_TOOL_ARGUMENTS.into()),
    }
}

fn opt_bool(fields: &serde_json::Map<String, Value>, key: &str) -> Result<Option<bool>, String> {
    match fields.get(key) {
        None => Ok(None),
        Some(Value::Bool(flag)) => Ok(Some(*flag)),
        Some(_) => Err(ERR_TOOL_ARGUMENTS.into()),
    }
}

fn str_array(fields: &serde_json::Map<String, Value>, key: &str) -> Result<Vec<String>, String> {
    match fields.get(key) {
        None => Ok(vec![]),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| ERR_TOOL_ARGUMENTS.into())
            })
            .collect(),
        Some(_) => Err(ERR_TOOL_ARGUMENTS.into()),
    }
}

fn int_array(fields: &serde_json::Map<String, Value>, key: &str) -> Result<Vec<i64>, String> {
    match fields.get(key) {
        None => Ok(vec![]),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_i64()
                    .ok_or_else(|| ERR_TOOL_ARGUMENTS.into())
            })
            .collect(),
        Some(_) => Err(ERR_TOOL_ARGUMENTS.into()),
    }
}

fn valid_coordinate(value: i64) -> bool {
    (-32768..=32767).contains(&value)
}

fn optional_enum(value: &str, choices: &[&str]) -> bool {
    value.is_empty() || choices.contains(&value)
}

fn keys_for(name: &str) -> Option<&'static [&'static str]> {
    match name {
        TOOL_STATUS => Some(&["include_disks", "include_network"]),
        TOOL_INSPECT => Some(&["max_depth", "interactive_only", "window_id", "filter_text"]),
        TOOL_OBSERVE => Some(&["annotate", "window_only", "window_id", "monitor"]),
        TOOL_CLICK => Some(&[
            "element_id", "x", "y", "button", "double", "hover_only", "modifiers",
        ]),
        TOOL_INPUT => Some(&["element_id", "text", "mode", "clear_first", "submit"]),
        TOOL_KEY => Some(&["keys", "repeat"]),
        TOOL_SCROLL => Some(&["direction", "distance", "x", "y", "from_xy", "to_xy"]),
        TOOL_LAUNCH => Some(&["name_or_path", "args", "cwd", "run_as_admin"]),
        TOOL_CONFIRM => Some(&["summary", "risk_action", "attachment_id"]),
        TOOL_PROCESSES => Some(&["filter", "sort_by", "limit"]),
        TOOL_PROCESS_MANAGE => Some(&["action", "pid", "name"]),
        TOOL_WINDOWS => Some(&["filter", "include_minimized"]),
        TOOL_WINDOW_CONTROL => Some(&[
            "window_id", "title_contains", "process_name", "action", "bounds",
        ]),
        TOOL_WAIT => Some(&[
            "window_title_contains", "text_contains", "role", "state", "timeout_ms",
        ]),
        TOOL_SHELL_EXEC => Some(&["command", "shell", "cwd", "timeout_sec", "run_as"]),
        TOOL_SCRIPT_RUN => Some(&[
            "content", "path", "interpreter", "args", "cwd", "keep_file", "timeout_sec",
        ]),
        TOOL_TERMINAL_OPEN => Some(&["shell", "command", "cwd", "title"]),
        TOOL_FS_LIST => Some(&["path", "pattern", "recursive", "limit"]),
        TOOL_FS_READ => Some(&["path", "offset_line", "max_lines"]),
        TOOL_FS_WRITE => Some(&["path", "content", "mode"]),
        TOOL_FS_MANAGE => Some(&[
            "action",
            "path",
            "target_path",
            "pattern",
            "contains",
            "recursive",
            "overwrite",
            "limit",
        ]),
        TOOL_DESKTOP_RDP => Some(&["action"]),
        TOOL_PROBE_METRICS => Some(&["action", "from", "to", "step"]),
        TOOL_DEVICE_OPS => Some(&["action", "hours"]),
        TOOL_CLIPBOARD => Some(&["action", "text"]),
        TOOL_POWER_SCREEN => Some(&["action", "duration_sec"]),
        _ => None,
    }
}

/// 校验基础设备工具参数（Go `ValidateTool` 的非音频/非浏览器分支）。
/// 音频工具请使用 `gh_music::validate_audio_args`；浏览器工具走 `validate_browser_tool`。
pub fn validate_base_tool(name: &str, raw: &[u8]) -> Result<(), String> {
    if is_browser_tool(name) {
        return validate_browser_tool(name, raw);
    }
    let Some(allowed) = keys_for(name) else {
        return Err(ERR_TOOL_ARGUMENTS.into());
    };
    if raw.len() > crate::tools::MAX_TOOL_ARGS_SIZE {
        return Err(ERR_TOOL_ARGUMENTS.into());
    }
    let value: Value = serde_json::from_slice(raw).map_err(|_| ERR_TOOL_ARGUMENTS.to_owned())?;
    let Value::Object(fields) = value else {
        return Err(ERR_TOOL_ARGUMENTS.into());
    };
    for (key, item) in &fields {
        if key.is_empty() || !allowed.contains(&key.as_str()) || item.is_null() {
            return Err(ERR_TOOL_ARGUMENTS.into());
        }
    }
    let invalid = || Err::<(), String>(ERR_TOOL_ARGUMENTS.into());

    let window_id = opt_str(&fields, "window_id")?;
    let action = opt_str(&fields, "action")?;
    let path = opt_str(&fields, "path")?;
    let cwd = opt_str(&fields, "cwd")?;
    let name_arg = opt_str(&fields, "name")?;
    let timeout_sec = opt_i64(&fields, "timeout_sec")?;

    let valid = match name {
        TOOL_STATUS => {
            opt_bool(&fields, "include_disks")?;
            opt_bool(&fields, "include_network")?;
            true
        }
        TOOL_OBSERVE => {
            opt_bool(&fields, "annotate")?;
            opt_bool(&fields, "window_only")?;
            let monitor = opt_i64(&fields, "monitor")?;
            window_id.len() <= 24 && monitor.map_or(true, |m| (0..=31).contains(&m))
        }
        TOOL_INSPECT => {
            opt_bool(&fields, "interactive_only")?;
            let max_depth = opt_i64(&fields, "max_depth")?;
            let filter_text = opt_str(&fields, "filter_text")?;
            max_depth.map_or(true, |d| (1..=12).contains(&d))
                && window_id.len() <= 24
                && chars_len(filter_text) <= 120
        }
        TOOL_PROCESSES => {
            let filter = opt_str(&fields, "filter")?;
            let limit = opt_i64(&fields, "limit")?;
            let sort_by = opt_str(&fields, "sort_by")?;
            chars_len(filter) <= 120
                && limit.map_or(true, |l| (1..=300).contains(&l))
                && optional_enum(sort_by, &["memory", "cpu", "pid", "name"])
        }
        TOOL_PROCESS_MANAGE => {
            let pid = opt_i64(&fields, "pid")?.unwrap_or(0);
            match action {
                "kill" | "kill_tree" => {
                    (pid > 0 || !name_arg.trim().is_empty())
                        && chars_len(name_arg) <= 256
                        && no_nul(name_arg)
                }
                "service_status" | "service_start" | "service_stop" | "service_restart" => {
                    !name_arg.trim().is_empty() && chars_len(name_arg) <= 256 && no_nul(name_arg)
                }
                _ => false,
            }
        }
        TOOL_WINDOWS => {
            opt_bool(&fields, "include_minimized")?;
            let filter = opt_str(&fields, "filter")?;
            chars_len(filter) <= 120
        }
        TOOL_WINDOW_CONTROL => {
            let title_contains = opt_str(&fields, "title_contains")?;
            let process_name = opt_str(&fields, "process_name")?;
            let bounds = int_array(&fields, "bounds")?;
            let window_id_ok = !window_id.is_empty()
                && window_id.len() <= 19
                && window_id.as_bytes()[0] != b'0'
                && window_id.bytes().all(|b| b.is_ascii_digit());
            let has_target = window_id_ok
                || !title_contains.trim().is_empty()
                || !process_name.trim().is_empty();
            let base = has_target
                && chars_len(title_contains) <= 120
                && chars_len(process_name) <= 120;
            match action {
                "focus" | "minimize" | "maximize" | "restore" | "close" => {
                    base && !fields.contains_key("bounds")
                }
                "move_resize" => {
                    base && bounds.len() == 4
                        && valid_coordinate(bounds[0])
                        && valid_coordinate(bounds[1])
                        && bounds[2] > 0
                        && bounds[2] <= 32767
                        && bounds[3] > 0
                        && bounds[3] <= 32767
                }
                _ => false,
            }
        }
        TOOL_WAIT => {
            let window_title = opt_str(&fields, "window_title_contains")?;
            let text_contains = opt_str(&fields, "text_contains")?;
            let role = opt_str(&fields, "role")?;
            let state = opt_str(&fields, "state")?;
            let timeout_ms = opt_i64(&fields, "timeout_ms")?;
            !format!("{window_title}{text_contains}{role}").trim().is_empty()
                && chars_len(window_title) <= 120
                && chars_len(text_contains) <= 120
                && chars_len(role) <= 64
                && optional_enum(state, &["appear", "disappear"])
                && timeout_ms.map_or(true, |t| (500..=30000).contains(&t))
        }
        TOOL_CLICK => {
            let element_id = opt_i64(&fields, "element_id")?;
            let x = opt_i64(&fields, "x")?;
            let y = opt_i64(&fields, "y")?;
            let button = opt_str(&fields, "button")?;
            opt_bool(&fields, "double")?;
            opt_bool(&fields, "hover_only")?;
            let modifiers = str_array(&fields, "modifiers")?;
            if let Some(id) = element_id {
                if !(1..=2147483647).contains(&id) {
                    return invalid();
                }
            }
            if x.is_some_and(|v| !valid_coordinate(v)) || y.is_some_and(|v| !valid_coordinate(v))
            {
                return invalid();
            }
            let target = (element_id.is_some() && x.is_none() && y.is_none())
                || (element_id.is_none() && x.is_some() && y.is_some());
            target
                && optional_enum(button, &["left", "right", "middle"])
                && modifiers.len() <= 4
                && modifiers.iter().all(|m| {
                    matches!(
                        m.to_ascii_lowercase().as_str(),
                        "ctrl" | "control" | "alt" | "shift" | "win" | "lwin" | "rwin"
                    )
                })
        }
        TOOL_INPUT => {
            let element_id = opt_i64(&fields, "element_id")?;
            if let Some(id) = element_id {
                if !(1..=2147483647).contains(&id) {
                    return invalid();
                }
            }
            let mode = opt_str(&fields, "mode")?;
            opt_bool(&fields, "clear_first")?;
            opt_bool(&fields, "submit")?;
            match fields.get("text") {
                Some(Value::String(text)) => {
                    chars_len(text) <= 20000
                        && no_nul(text)
                        && optional_enum(mode, &["auto", "paste", "type"])
                }
                _ => false,
            }
        }
        TOOL_KEY => {
            let keys = str_array(&fields, "keys")?;
            let repeat = opt_i64(&fields, "repeat")?;
            (1..=5).contains(&keys.len())
                && repeat.map_or(true, |r| (1..=50).contains(&r))
                && keys.iter().all(|key| (1..=24).contains(&key.len()))
        }
        TOOL_SCROLL => {
            let from_xy = int_array(&fields, "from_xy")?;
            let to_xy = int_array(&fields, "to_xy")?;
            let x = opt_i64(&fields, "x")?;
            let y = opt_i64(&fields, "y")?;
            if x.is_some_and(|v| !valid_coordinate(v)) || y.is_some_and(|v| !valid_coordinate(v))
            {
                return invalid();
            }
            if !from_xy.is_empty() || !to_xy.is_empty() {
                from_xy.len() == 2
                    && to_xy.len() == 2
                    && from_xy.iter().chain(to_xy.iter()).all(|v| valid_coordinate(*v))
            } else {
                let direction = opt_str(&fields, "direction")?;
                let distance = opt_i64(&fields, "distance")?.unwrap_or(0);
                matches!(direction, "up" | "down" | "left" | "right")
                    && (0..=5000).contains(&distance)
                    && (x.is_none() == y.is_none())
            }
        }
        TOOL_LAUNCH => {
            let app = opt_str(&fields, "name_or_path")?;
            let launch_args = opt_str(&fields, "args")?;
            opt_bool(&fields, "run_as_admin")?;
            !app.trim().is_empty()
                && chars_len(app) <= 512
                && no_path_breaks(app)
                && chars_len(launch_args) <= 2000
                && no_nul(launch_args)
                && chars_len(cwd) <= 512
                && no_path_breaks(cwd)
        }
        TOOL_SHELL_EXEC => {
            let command = opt_str(&fields, "command")?;
            let shell = opt_str(&fields, "shell")?;
            let run_as = opt_str(&fields, "run_as")?;
            !command.trim().is_empty()
                && chars_len(command) <= 32000
                && no_nul(command)
                && optional_enum(shell, &["powershell", "pwsh", "cmd", "sh", "bash", "ash"])
                && chars_len(cwd) <= 512
                && no_path_breaks(cwd)
                && timeout_sec.map_or(true, |t| (1..=600).contains(&t))
                && optional_enum(run_as, &["admin", "system"])
        }
        TOOL_SCRIPT_RUN => {
            let interpreter = opt_str(&fields, "interpreter")?;
            let args_list = str_array(&fields, "args")?;
            opt_bool(&fields, "keep_file")?;
            let content = match fields.get("content") {
                None => None,
                Some(Value::String(text)) => Some(text.as_str()),
                Some(_) => return invalid(),
            };
            let has_content = content.is_some_and(|c| !c.trim().is_empty());
            let has_path = !path.trim().is_empty();
            (has_content || has_path)
                && content.map_or(true, |c| chars_len(c) <= 100000 && no_nul(c))
                && chars_len(path) <= 512
                && no_path_breaks(path)
                && optional_enum(
                    interpreter,
                    &[
                        "powershell", "pwsh", "cmd", "sh", "bash", "ash", "python", "python3",
                        "auto",
                    ],
                )
                && args_list.len() <= 64
                && chars_len(cwd) <= 512
                && no_path_breaks(cwd)
                && timeout_sec.map_or(true, |t| (1..=600).contains(&t))
                && args_list.iter().all(|a| chars_len(a) <= 1000 && no_nul(a))
        }
        TOOL_TERMINAL_OPEN => {
            let shell = opt_str(&fields, "shell")?;
            let command = opt_str(&fields, "command")?;
            let title = opt_str(&fields, "title")?;
            optional_enum(shell, &["powershell", "pwsh", "wt", "cmd"])
                && chars_len(command) <= 8000
                && no_nul(command)
                && chars_len(cwd) <= 512
                && no_path_breaks(cwd)
                && chars_len(title) <= 120
                && no_path_breaks(title)
        }
        TOOL_FS_LIST => {
            let pattern = opt_str(&fields, "pattern")?;
            let limit = opt_i64(&fields, "limit")?;
            opt_bool(&fields, "recursive")?;
            !path.trim().is_empty()
                && chars_len(path) <= 512
                && no_path_breaks(path)
                && chars_len(pattern) <= 120
                && no_path_breaks(pattern)
                && limit.map_or(true, |l| (1..=500).contains(&l))
        }
        TOOL_FS_READ => {
            let offset_line = opt_i64(&fields, "offset_line")?;
            let max_lines = opt_i64(&fields, "max_lines")?;
            !path.trim().is_empty()
                && chars_len(path) <= 512
                && no_path_breaks(path)
                && offset_line.map_or(true, |o| o >= 1)
                && max_lines.map_or(true, |m| (1..=2000).contains(&m))
        }
        TOOL_FS_WRITE => {
            let mode = opt_str(&fields, "mode")?;
            match fields.get("content") {
                Some(Value::String(content)) => {
                    !path.trim().is_empty()
                        && chars_len(path) <= 512
                        && no_path_breaks(path)
                        && chars_len(content) <= 100000
                        && no_nul(content)
                        && optional_enum(mode, &["overwrite", "append"])
                }
                _ => false,
            }
        }
        TOOL_FS_MANAGE => {
            let target_path = opt_str(&fields, "target_path")?;
            let pattern = opt_str(&fields, "pattern")?;
            let contains = opt_str(&fields, "contains")?;
            opt_bool(&fields, "recursive")?;
            opt_bool(&fields, "overwrite")?;
            let limit = opt_i64(&fields, "limit")?;
            let path_ok = !path.trim().is_empty() && chars_len(path) <= 512 && no_path_breaks(path);
            let target_ok =
                !target_path.trim().is_empty() && chars_len(target_path) <= 512 && no_path_breaks(target_path);
            let pattern_ok = chars_len(pattern) <= 128
                && no_path_breaks(pattern)
                && !pattern.contains("..")
                && !pattern.contains(['/', '\\']);
            let contains_ok = chars_len(contains) <= 200 && no_nul(contains);
            let limit_ok = limit.map_or(true, |l| (1..=200).contains(&l));
            path_ok
                && pattern_ok
                && contains_ok
                && limit_ok
                && match action {
                    "stat" | "mkdir" | "delete" | "search" => target_path.is_empty(),
                    "move" | "copy" => target_ok,
                    _ => false,
                }
        }
        TOOL_DESKTOP_RDP => matches!(action, "preflight" | "unlock" | "lock"),
        TOOL_PROBE_METRICS => {
            let from = opt_i64(&fields, "from")?;
            let to = opt_i64(&fields, "to")?;
            let step = opt_str(&fields, "step")?;
            optional_enum(action, &["overview", "host_history", "tcping_series"])
                && optional_enum(step, &["auto", "raw", "1m", "1h"])
                && from.map_or(true, |f| f >= 0)
                && to.map_or(true, |t| t >= 1)
                && match (from, to) {
                    (Some(f), Some(t)) => t > f,
                    _ => true,
                }
        }
        TOOL_DEVICE_OPS => {
            let hours = opt_i64(&fields, "hours")?;
            match action {
                "collect_logs" => hours.map_or(true, |h| (1..=168).contains(&h)),
                "history" | "restart_helper" | "restart_agent" | "reboot" | "wake"
                | "screen_off" => hours.is_none(),
                _ => false,
            }
        }
        TOOL_CLIPBOARD => match action {
            "get" | "clear" => {
                opt_str(&fields, "text")?;
                true
            }
            "set" => match fields.get("text") {
                Some(Value::String(text)) => chars_len(text) <= 100000 && no_nul(text),
                _ => false,
            },
            _ => false,
        },
        TOOL_POWER_SCREEN => {
            let duration = opt_i64(&fields, "duration_sec")?;
            matches!(action, "wake" | "keep_awake" | "screen_off" | "lock_workstation")
                && duration.map_or(true, |d| (1..=86400).contains(&d))
        }
        TOOL_CONFIRM => {
            let summary = opt_str(&fields, "summary")?;
            let risk_action = opt_str(&fields, "risk_action")?;
            let attachment_id = opt_str(&fields, "attachment_id")?;
            (1..=1500).contains(&summary.len())
                && (1..=240).contains(&risk_action.len())
                && attachment_id.len() <= 26
        }
        _ => false,
    };
    if valid {
        Ok(())
    } else {
        invalid()
    }
}

const BROWSER_TAB_ACTIONS: &[&str] = &[
    "list", "open", "navigate", "activate", "close", "reload", "back", "forward",
];
const BROWSER_DOM_ACTIONS: &[&str] = &[
    "click", "double_click", "right_click", "click_link", "fill", "clear", "press_key", "select",
    "check", "hover", "focus", "scroll", "scroll_to_view", "wait", "switch_frame",
    "switch_top_frame", "list_frames", "exists", "get_text", "get_html", "get_attr", "get_similar",
    "get_value", "get_select", "get_options", "get_checked", "get_rect", "get_parent",
    "get_children", "get_siblings", "get_title", "get_url", "get_source", "cookie_get",
    "cookie_set",
];
const BROWSER_STEP_EXTRA: &[&str] = &[
    "open", "navigate", "activate", "close", "reload", "back", "forward", "inspect",
];
const BROWSER_TOOL_EXTRA: &[&str] = &["screenshot_element", "screenshot_tab", "batch"];

fn browser_step_actions() -> Vec<&'static str> {
    BROWSER_DOM_ACTIONS
        .iter()
        .chain(BROWSER_STEP_EXTRA.iter())
        .copied()
        .collect()
}

fn browser_tool_actions() -> Vec<&'static str> {
    browser_step_actions()
        .into_iter()
        .chain(BROWSER_TOOL_EXTRA.iter().copied())
        .collect()
}

fn browser_bound(value: Option<i64>, minimum: i64, maximum: i64) -> bool {
    value.map_or(true, |v| (minimum..=maximum).contains(&v))
}

fn browser_scalar(value: Option<&Value>) -> bool {
    matches!(
        value,
        Some(Value::String(_) | Value::Bool(_) | Value::Number(_))
    )
}

fn browser_selection(value: Option<&Value>) -> bool {
    match value {
        Some(Value::String(_) | Value::Number(_)) => true,
        Some(Value::Array(items)) => {
            (1..=100).contains(&items.len()) && items.iter().all(|item| item.is_string())
        }
        _ => false,
    }
}

/// Go `validBrowserURL`：仅允许 http/https（须有主机名、禁止 userinfo）与本机 file 绝对路径。
fn valid_browser_url(raw: &str) -> bool {
    if raw.len() > 4096 {
        return false;
    }
    let Some((scheme, rest)) = raw.split_once(':') else {
        return false;
    };
    let scheme = scheme.to_ascii_lowercase();
    match scheme.as_str() {
        "http" | "https" => {
            let Some(rest) = rest.strip_prefix("//") else {
                return false;
            };
            let authority = rest
                .split(['/', '?', '#'])
                .next()
                .unwrap_or_default();
            if authority.contains('@') || authority.is_empty() {
                return false;
            }
            let host = if let Some(bracketed) = authority.strip_prefix('[') {
                bracketed.split(']').next().unwrap_or_default()
            } else {
                authority.split(':').next().unwrap_or_default()
            };
            !host.is_empty()
                && !host.contains(char::is_whitespace)
                && !raw.contains(char::is_whitespace)
                && !raw.contains(['\\'])
        }
        "file" => {
            let Some(rest) = rest.strip_prefix("//") else {
                return false;
            };
            let path = rest.split(['?', '#']).next().unwrap_or_default();
            let host = path.split('/').next().unwrap_or_default();
            host.is_empty() && path.starts_with('/') && !raw.contains(char::is_whitespace)
        }
        _ => false,
    }
}

/// 校验浏览器工具参数（Go `ValidateBrowserTool`，含 steps 递归与动作级定位符要求）。
pub fn validate_browser_tool(name: &str, raw: &[u8]) -> Result<(), String> {
    validate_browser_tool_inner(name, raw, false)
}

fn validate_browser_tool_inner(name: &str, raw: &[u8], step: bool) -> Result<(), String> {
    let invalid = || Err::<(), String>(ERR_TOOL_ARGUMENTS.into());
    if raw.len() > crate::tools::MAX_TOOL_ARGS_SIZE {
        return invalid();
    }
    let value: Value = serde_json::from_slice(raw).map_err(|_| ERR_TOOL_ARGUMENTS.to_owned())?;
    let Value::Object(fields) = value else {
        return invalid();
    };

    let common: &[&str] = &["browser", "tab_id", "frame_id"];
    let inspect: &[&str] = &["filter_text", "include_text", "max_elements"];
    let nav: &[&str] = &[
        "url", "title_contains", "title_regex", "url_contains", "index", "new_tab",
        "wait_complete", "timeout_ms",
    ];
    let dom: &[&str] = &[
        "gh_id", "xpath", "selector", "text", "value", "key", "modifiers", "clear_first", "submit",
        "state", "text_contains", "all", "attribute", "attributes", "direction", "distance",
        "pages", "name", "path", "http_only", "secure", "same_site", "expiration_date",
    ];
    let mut keys: Vec<&str> = common.to_vec();
    let actions: Vec<&str> = match name {
        TOOL_BROWSER_EXT_MANAGE => {
            keys = vec!["action", "browser"];
            vec!["status", "install", "uninstall"]
        }
        TOOL_BROWSER_TABS => {
            keys.push("action");
            keys.extend_from_slice(nav);
            BROWSER_TAB_ACTIONS.to_vec()
        }
        TOOL_BROWSER_INSPECT => {
            keys.extend_from_slice(inspect);
            vec![]
        }
        TOOL_BROWSER_READ => {
            keys.extend_from_slice(&[
                "mode",
                "selector",
                "xpath",
                "filter_text",
                "offset",
                "max_chars",
                "max_items",
            ]);
            vec![]
        }
        TOOL_BROWSER_EVAL => {
            keys.extend_from_slice(&["script", "args"]);
            vec![]
        }
        TOOL_BROWSER_ACT => {
            keys.push("action");
            keys.extend_from_slice(inspect);
            keys.extend_from_slice(nav);
            keys.extend_from_slice(dom);
            if step {
                keys.retain(|key| *key != "browser");
                browser_step_actions()
            } else {
                keys.push("steps");
                browser_tool_actions()
            }
        }
        _ => return invalid(),
    };

    let action = opt_str(&fields, "action")?;
    if !actions.is_empty() && !actions.contains(&action) {
        return invalid();
    }
    for (key, item) in &fields {
        if !keys.contains(&key.as_str()) || item.is_null() {
            return invalid();
        }
    }

    let browser = opt_str(&fields, "browser")?;
    let tab_id = opt_i64(&fields, "tab_id")?;
    let frame_id = opt_i64(&fields, "frame_id")?;
    let index = opt_i64(&fields, "index")?;
    let gh_id = opt_i64(&fields, "gh_id")?;
    let max_elements = opt_i64(&fields, "max_elements")?;
    let offset = opt_i64(&fields, "offset")?;
    let max_chars = opt_i64(&fields, "max_chars")?;
    let max_items = opt_i64(&fields, "max_items")?;
    let timeout_ms = opt_i64(&fields, "timeout_ms")?;
    let distance = opt_i64(&fields, "distance")?;
    let pages = opt_i64(&fields, "pages")?;
    let title_contains = opt_str(&fields, "title_contains")?;
    let title_regex = opt_str(&fields, "title_regex")?;
    let url_contains = opt_str(&fields, "url_contains")?;
    let xpath = opt_str(&fields, "xpath")?;
    let selector = opt_str(&fields, "selector")?;
    let text = opt_str(&fields, "text")?;
    let text_contains = opt_str(&fields, "text_contains")?;
    let filter_text = opt_str(&fields, "filter_text")?;
    let read_mode = opt_str(&fields, "mode")?;
    let key_arg = opt_str(&fields, "key")?;
    let modifiers = str_array(&fields, "modifiers")?;
    let name_arg = opt_str(&fields, "name")?;
    let path = opt_str(&fields, "path")?;
    let attribute = opt_str(&fields, "attribute")?;
    let attributes = str_array(&fields, "attributes")?;
    let state = opt_str(&fields, "state")?;
    let direction = opt_str(&fields, "direction")?;
    let same_site = opt_str(&fields, "same_site")?;
    let url = opt_str(&fields, "url")?;
    opt_bool(&fields, "new_tab")?;
    opt_bool(&fields, "wait_complete")?;
    opt_bool(&fields, "include_text")?;
    opt_bool(&fields, "clear_first")?;
    opt_bool(&fields, "submit")?;
    opt_bool(&fields, "all")?;
    opt_bool(&fields, "http_only")?;
    opt_bool(&fields, "secure")?;
    let expiration_date = match fields.get("expiration_date") {
        None => None,
        Some(Value::Number(num)) => num
            .as_f64()
            .map(Some)
            .ok_or_else(|| ERR_TOOL_ARGUMENTS.to_owned())?,
        Some(_) => return invalid(),
    };
    if !optional_enum(browser, &["chrome", "edge"])
        || !browser_bound(tab_id, 1, 2147483647)
        || !browser_bound(frame_id, 0, 2147483647)
        || !browser_bound(index, 0, 2147483647)
        || !browser_bound(gh_id, 1, 2147483647)
        || !browser_bound(max_elements, 1, 400)
        || !browser_bound(offset, 0, 500000)
        || !browser_bound(max_chars, 200, 40000)
        || !browser_bound(max_items, 1, 300)
        || !browser_bound(timeout_ms, 1, 30000)
        || !browser_bound(distance, 0, 50000)
        || !browser_bound(pages, 1, 20)
        || title_contains.len() > 200
        || title_regex.len() > 120
        || url_contains.len() > 200
        || xpath.len() > 2048
        || selector.len() > 2048
        || text.len() > 1000
        || text_contains.len() > 1000
        || filter_text.len() > 200
        || !optional_enum(read_mode, &["article", "links", "tables", "headings", "meta"])
        || key_arg.len() > 64
        || modifiers.len() > 4
        || modifiers
            .iter()
            .any(|m| !matches!(m.as_str(), "Ctrl" | "Control" | "Alt" | "Shift" | "Meta" | "Cmd"))
        || name_arg.len() > 256
        || path.len() > 2048
        || attribute.len() > 100
        || attributes.len() > 32
        || attributes.iter().any(|a| a.is_empty() || a.len() > 100)
        || !optional_enum(state, &["appear", "disappear", "text_contains", "complete"])
        || !optional_enum(direction, &["up", "down", "left", "right"])
        || !optional_enum(same_site, &["no_restriction", "lax", "strict", "unspecified"])
        || expiration_date.is_some_and(|d| d < 0.0)
    {
        return invalid();
    }
    if !title_regex.is_empty() && regex::Regex::new(title_regex).is_err() {
        return invalid();
    }
    if !url.is_empty() && !valid_browser_url(url) {
        return invalid();
    }
    if name == TOOL_BROWSER_EVAL {
        let script = opt_str(&fields, "script")?;
        let args = match fields.get("args") {
            None => 0,
            Some(Value::Array(items)) => items.len(),
            Some(_) => return invalid(),
        };
        if script.trim().is_empty() || script.len() > 64000 || args > 64 {
            return invalid();
        }
    }
    let steps = match fields.get("steps") {
        None => None,
        Some(Value::Array(items)) => Some(items),
        Some(_) => return invalid(),
    };
    if action != "batch" && steps.is_some() {
        return invalid();
    }
    let has_locator =
        gh_id.is_some() || !xpath.is_empty() || !selector.is_empty() || !text.is_empty();
    let value_arg = fields.get("value");
    let valid = match action {
        "open" | "navigate" => !url.is_empty(),
        "batch" => {
            let Some(items) = steps else { return invalid() };
            if !(1..=32).contains(&items.len()) {
                false
            } else {
                items.iter().all(|item| {
                    serde_json::to_vec(item)
                        .map(|raw| validate_browser_tool_inner(name, &raw, true).is_ok())
                        .unwrap_or(false)
                })
            }
        }
        "wait" => {
            state == "complete"
                || (has_locator && (state != "text_contains" || !text_contains.is_empty()))
        }
        "fill" => has_locator && browser_scalar(value_arg),
        "check" => {
            has_locator
                && match value_arg {
                    None => true,
                    Some(Value::Bool(_)) => true,
                    _ => false,
                }
        }
        "select" => has_locator && (index.is_some() || browser_selection(value_arg)),
        "cookie_set" => !name_arg.trim().is_empty() && browser_scalar(value_arg),
        "press_key" => !key_arg.trim().is_empty(),
        "switch_frame" => has_locator || frame_id.is_some(),
        "click" | "double_click" | "right_click" | "click_link" | "clear" | "hover" | "focus"
        | "scroll_to_view" | "exists" | "get_text" | "get_html" | "get_attr" | "get_similar"
        | "get_value" | "get_select" | "get_options" | "get_checked" | "get_rect" | "get_parent"
        | "get_children" | "get_siblings" | "screenshot_element" => has_locator,
        _ => true,
    };
    if valid {
        Ok(())
    } else {
        invalid()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn check(name: &str, args: Value) -> Result<(), String> {
        validate_base_tool(name, args.to_string().as_bytes())
    }

    #[test]
    fn fs_contracts_match_go_limits() {
        assert!(check(TOOL_FS_READ, json!({"path":"a.txt","max_lines":2000})).is_ok());
        assert!(check(TOOL_FS_READ, json!({"path":"a.txt","max_lines":2001})).is_err());
        assert!(check(TOOL_FS_READ, json!({"path":"a.txt","max_bytes":1024})).is_err());
        assert!(check(TOOL_FS_WRITE, json!({"path":"a.txt","content":"x","mode":"append"})).is_ok());
        assert!(check(TOOL_FS_WRITE, json!({"path":"a.txt","content":"x","mode":"create_new"})).is_err());
        assert!(check(TOOL_FS_WRITE, json!({"path":"a.txt","content":"x","append":true})).is_err());
        assert!(check(TOOL_CLIPBOARD, json!({"action":"clear"})).is_ok());
        assert!(check(TOOL_POWER_SCREEN, json!({"action":"keep_awake","duration_sec":86400})).is_ok());
        assert!(check(TOOL_POWER_SCREEN, json!({"action":"keep_awake","duration_sec":86401})).is_err());
    }

    #[test]
    fn process_and_shell_contracts_match_go() {
        assert!(check(TOOL_PROCESS_MANAGE, json!({"action":"kill","name":"notepad.exe"})).is_ok());
        assert!(check(TOOL_PROCESS_MANAGE, json!({"action":"terminate","pid":1})).is_err());
        assert!(check(TOOL_PROCESS_MANAGE, json!({"action":"service_status"})).is_err());
        assert!(check(TOOL_SHELL_EXEC, json!({"command":"dir","timeout_sec":600})).is_ok());
        assert!(check(TOOL_SHELL_EXEC, json!({"command":"dir","timeout_sec":601})).is_err());
        assert!(check(TOOL_SHELL_EXEC, json!({"command":"dir","run_as":"current"})).is_err());
        assert!(check(TOOL_SCRIPT_RUN, json!({"content":"echo hi","interpreter":"auto"})).is_ok());
        assert!(check(TOOL_SCRIPT_RUN, json!({})).is_err());
    }

    #[test]
    fn browser_contracts_match_go() {
        assert!(check(TOOL_BROWSER_ACT, json!({"action":"click","gh_id":3})).is_ok());
        assert!(check(TOOL_BROWSER_ACT, json!({"action":"click"})).is_err());
        assert!(check(
            TOOL_BROWSER_ACT,
            json!({"action":"batch","steps":[{"action":"get_title"},{"action":"click","selector":"#a"}]})
        )
        .is_ok());
        assert!(check(
            TOOL_BROWSER_ACT,
            json!({"action":"batch","steps":[{"action":"screenshot_tab"}]})
        )
        .is_err());
        assert!(check(TOOL_BROWSER_ACT, json!({"action":"fill","selector":"#a","value":"x"})).is_ok());
        assert!(check(TOOL_BROWSER_ACT, json!({"action":"open","url":"https://example.com"})).is_ok());
        assert!(check(TOOL_BROWSER_ACT, json!({"action":"open","url":"ftp://example.com"})).is_err());
        assert!(check(TOOL_BROWSER_EVAL, json!({"script":"return 1"})).is_ok());
        assert!(check(TOOL_BROWSER_EVAL, json!({"script":" "})).is_err());
        assert!(check(TOOL_BROWSER_EXT_MANAGE, json!({"action":"remove"})).is_err());
        assert!(check(TOOL_BROWSER_READ, json!({})).is_ok());
        assert!(check(TOOL_BROWSER_READ, json!({"mode":"tables","max_items":20})).is_ok());
        assert!(check(TOOL_BROWSER_READ, json!({"mode":"invalid"})).is_err());
        assert!(check(TOOL_BROWSER_ACT, json!({"action":"press_key","key":"Escape"})).is_ok());
        assert!(check(TOOL_BROWSER_ACT, json!({"action":"press_key","key":"Enter","modifiers":["Ctrl"]})).is_ok());
        assert!(check(TOOL_BROWSER_ACT, json!({"action":"press_key"})).is_err());
        assert!(check(TOOL_BROWSER_ACT, json!({"action":"double_click","gh_id":2})).is_ok());
        assert!(check(TOOL_BROWSER_ACT, json!({"action":"right_click","selector":"#row"})).is_ok());
        assert!(check(TOOL_BROWSER_ACT, json!({"action":"clear","selector":"#q"})).is_ok());
        assert!(check(TOOL_BROWSER_ACT, json!({"action":"clear"})).is_err());
        assert!(check(TOOL_BROWSER_ACT, json!({"action":"switch_frame","frame_id":12})).is_ok());
        assert!(check(TOOL_BROWSER_ACT, json!({"action":"switch_frame","selector":"iframe#box"})).is_ok());
        assert!(check(TOOL_BROWSER_ACT, json!({"action":"switch_frame"})).is_err());
        assert!(check(TOOL_FS_MANAGE, json!({"action":"stat","path":"/tmp/a"})).is_ok());
        assert!(check(TOOL_FS_MANAGE, json!({"action":"move","path":"/tmp/a","target_path":"/tmp/b"})).is_ok());
        assert!(check(TOOL_FS_MANAGE, json!({"action":"move","path":"/tmp/a"})).is_err());
        assert!(check(TOOL_DESKTOP_RDP, json!({"action":"unlock"})).is_ok());
        assert!(check(TOOL_DESKTOP_RDP, json!({"action":"bad"})).is_err());
        assert!(check(TOOL_PROBE_METRICS, json!({})).is_ok());
        assert!(check(TOOL_PROBE_METRICS, json!({"action":"host_history","from":100,"to":200,"step":"1m"})).is_ok());
        assert!(check(TOOL_PROBE_METRICS, json!({"action":"host_history","from":200,"to":100})).is_err());
        assert!(check(TOOL_DEVICE_OPS, json!({"action":"history"})).is_ok());
        assert!(check(TOOL_DEVICE_OPS, json!({"action":"collect_logs","hours":12})).is_ok());
        assert!(check(TOOL_DEVICE_OPS, json!({"action":"restart_helper","hours":12})).is_err());
    }
}
