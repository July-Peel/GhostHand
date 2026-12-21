//! Core 能力报告生成与工具执行分派实现：按真实本地能力与原生 Helper/APK 桥接状态动态上报工具与资源（对齐 H02.1/H02.4）。

use std::sync::Arc;
use std::time::Duration;
use tokio::sync::oneshot;

use gh_protocol::{
    now_unix_ms, sha256_hex, CapabilitiesReport, Capability, CapsReportPayload, ErrorCode, Lane,
    MCPCall, MCPResource, MCPResult, MCPTool, Platform, TaskAssignment, TaskResultPayload,
    TaskState, BRAIN_TASK_CAPABILITY, TOOL_BROWSER_ACT, TOOL_BROWSER_EXT_MANAGE,
    TOOL_BROWSER_INSPECT, TOOL_BROWSER_TABS, TOOL_CLICK, TOOL_CLIPBOARD, TOOL_FS_LIST,
    TOOL_FS_READ, TOOL_FS_WRITE, TOOL_INPUT, TOOL_INSPECT, TOOL_KEY, TOOL_LAUNCH,
    TOOL_MUSIC_CONTROL, TOOL_MUSIC_DOWNLOAD, TOOL_MUSIC_PLAY, TOOL_MUSIC_SEARCH, TOOL_OBSERVE,
    TOOL_POWER_SCREEN, TOOL_PROCESSES, TOOL_PROCESS_MANAGE, TOOL_SCRIPT_RUN, TOOL_SCROLL,
    TOOL_SHELL_EXEC, TOOL_STATUS, TOOL_TERMINAL_OPEN, TOOL_TTS_CONTROL, TOOL_TTS_SPEAK,
    TOOL_TTS_VOICES, TOOL_WAIT, TOOL_WINDOWS, TOOL_WINDOW_CONTROL, UploadTicketPayload,
};
use serde_json::{json, value::to_raw_value, Value};
use sha2::{Digest, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};

use super::tool_exec::{execute_core_or_native_tool, is_native_delegated_tool};
use super::{build_status_result, validate_mcp_call, TaskInventory};
use crate::audio::CoreAudioRuntime;
use crate::config::CORE_VERSION;
use crate::identity::current_goarch;
use crate::ipc::{NativeHelperBridge, NativeHelperSnapshot};

/// 读取当前宿主电池电量百分比与充电状态（Windows WinRT PowerManager）。
#[cfg(windows)]
pub fn battery() -> Option<(i32, bool)> {
    use windows::System::Power::{BatteryStatus, PowerManager};
    let status = PowerManager::BatteryStatus().ok()?;
    let pct = PowerManager::RemainingChargePercent().ok()?;
    (status != BatteryStatus::NotPresent && (0..=100).contains(&pct))
        .then_some((pct, status == BatteryStatus::Charging))
}

/// 读取当前宿主电池电量百分比与充电状态（Linux/Android sysfs）。
#[cfg(not(windows))]
pub fn battery() -> Option<(i32, bool)> {
    std::fs::read_dir("/sys/class/power_supply")
        .ok()?
        .flatten()
        .find_map(|e| {
            let read = |field: &str| std::fs::read_to_string(e.path().join(field)).ok();
            if read("type")?.trim() != "Battery" {
                return None;
            }
            let pct: i32 = read("capacity")?.trim().parse().ok()?;
            let charging = match read("status")?.trim() {
                "Charging" => true,
                "Discharging" | "Not charging" | "Full" => false,
                _ => return None,
            };
            (0..=100).contains(&pct).then_some((pct, charging))
        })
}

/// Core 进程启动时刻（首次调用状态采集时初始化），用于计算真实运行时长。
static CORE_STARTED_AT: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

/// 返回当前 Core 进程已运行秒数。
fn core_uptime_sec() -> u64 {
    CORE_STARTED_AT
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_secs()
}

/// 构造设备基础状态 JSON 载荷（不携带任务清单时运行时任务字段返回 `null` 而不是伪造的 0）。
pub fn status(platform: &Platform, version: &str) -> Value {
    status_with_tasks(platform, version, None)
}

/// 构造设备基础状态 JSON 载荷，并在可获取任务清单时上报真实的活跃任务数与排队深度。
///
/// `device` 只包含设备侧采集结果，`core` 只包含 Core 进程自身的运行时指标；采集失败的字段
/// 一律返回 `null`，绝不使用伪造的 0 代替。
pub fn status_with_tasks(
    platform: &Platform,
    version: &str,
    tasks: Option<&TaskInventory>,
) -> Value {
    let power = battery();
    let sampled_at = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or_default();
    let (cpu_pct, memory) = runtime_memory_cpu();
    let disks = disk_status();
    let networks = network_addresses();
    let task_list = tasks.map(TaskInventory::list);
    let active_tasks = task_list.as_ref().map(|list| list.len() as u64);
    // 排队深度来自任务清单中仍处于 queued 状态的真实任务数。
    let queue_depth = task_list.as_ref().map(|list| {
        list.iter()
            .filter(|task| task.state == gh_protocol::TaskState::Queued)
            .count() as u64
    });
    json!({
        "sampled_at": sampled_at,
        "device": {
            "platform": platform.as_str(),
            "arch": current_goarch(),
            "os_version": std::env::consts::OS,
            "desktop_state": if platform == &Platform::Linux { "headless" } else { "no_session" },
            "battery": power.map(|p| json!({"percent": p.0, "charging": p.1})),
            "displays": Value::Null,
            "disks": disks,
            "network": { "local_ips": networks },
            "account_privilege": Value::Null,
            "helper_permissions": {
                "desktop_helper": platform == &Platform::Windows || platform == &Platform::Android,
                "shell": matches!(platform, Platform::Windows | Platform::Linux)
            }
        },
        "core": {
            "version": version,
            "pid": std::process::id(),
            "uptime_sec": core_uptime_sec(),
            "cpu_pct": cpu_pct,
            "memory": memory,
            "active_tasks": active_tasks,
            "queue_depth": queue_depth
        },
        "errors": []
    })
}

/// 从 Windows/Android 原生 Helper 状态响应中取出统一的 `{ device, core, ... }` 载荷。
fn unwrap_native_status(value: Value) -> Option<Value> {
    if value.get("device").is_some() {
        return Some(value);
    }
    let mut data = value.get("data")?.clone();
    data.get("device")?;
    // Windows Helper 把 `sampled_at`/`errors` 放在 `data` 同级，Android 则嵌在
    // `data` 内部；这里统一提升到设备载荷上，避免丢失字段级错误。
    if let Some(object) = data.as_object_mut() {
        for key in ["sampled_at", "errors"] {
            if !object.contains_key(key) {
                if let Some(outer) = value.get(key) {
                    object.insert(key.to_owned(), outer.clone());
                }
            }
        }
    }
    Some(data)
}

/// 用原生设备采集结果覆盖 Core 的设备字段，同时保留 Rust Core 自己的运行时指标。
fn merge_native_status(mut base: Value, native: Value) -> Value {
    let Some(native) = unwrap_native_status(native) else {
        return append_status_error(base, "helper:invalid_status_payload");
    };
    if let (Some(base_device), Some(native_device)) = (
        base.get_mut("device").and_then(Value::as_object_mut),
        native.get("device").and_then(Value::as_object),
    ) {
        for (key, value) in native_device {
            if key == "helper_permissions" {
                if let (Some(base_permissions), Some(native_permissions)) = (
                    base_device.get_mut(key).and_then(Value::as_object_mut),
                    value.as_object(),
                ) {
                    for (permission, permission_value) in native_permissions {
                        base_permissions.insert(permission.clone(), permission_value.clone());
                    }
                    continue;
                }
            }
            base_device.insert(key.clone(), value.clone());
        }
    }
    if let Some(sampled_at) = native.get("sampled_at") {
        base["sampled_at"] = sampled_at.clone();
    }
    if let Some(native_errors) = native.get("errors").and_then(Value::as_array) {
        if let Some(errors) = base.get_mut("errors").and_then(Value::as_array_mut) {
            for error in native_errors {
                if !errors.contains(error) {
                    errors.push(error.clone());
                }
            }
        }
    }
    base
}

/// 将状态采集失败追加到字段级错误列表，保留其余已成功采集的字段。
fn append_status_error(mut base: Value, error: impl Into<String>) -> Value {
    if let Some(errors) = base.get_mut("errors").and_then(Value::as_array_mut) {
        errors.push(Value::String(error.into()));
    }
    base
}

/// Capture a real frame through the native helper and upload it with a controller ticket.
/// The Core never fabricates a screenshot when the platform helper is unavailable.
pub async fn capture_and_upload(
    cfg: &crate::config::CoreConfig,
    native: &Arc<NativeHelperBridge>,
    task_id: &str,
    request_id: &str,
    upload_id: &str,
    ticket: UploadTicketPayload,
) -> Result<(String, Value), String> {
    if ticket.task_id != task_id || ticket.request_id != request_id || ticket.upload_id != upload_id {
        return Err("E_UPLOAD_TICKET_MISMATCH".into());
    }
    if ticket.expires_at <= now_unix_ms() && ticket.attachment_id.is_empty() {
        return Err("E_UPLOAD_TICKET_EXPIRED".into());
    }
    if !ticket.attachment_id.is_empty() {
        return Ok((ticket.attachment_id.clone(), json!({"attachment_id": ticket.attachment_id, "idempotent": true})));
    }
    let response = native.call_method("mcp.call", json!({
        "call_id": request_id,
        "task_id": task_id,
        "tool_name": TOOL_OBSERVE,
        "arguments": {"quality": 82, "window_only": false},
        "approved": true
    }), Duration::from_secs(30)).await?;
    // Android returns `image_base64`, while the Windows Helper serializes the
    // byte[] as `jpeg`.  Accept both native wire representations without ever
    // treating a missing/failed capture as a fabricated image.
    let encoded = response.pointer("/data/image_base64").and_then(Value::as_str)
        .or_else(|| response.get("image_base64").and_then(Value::as_str))
        .or_else(|| response.get("jpeg").and_then(Value::as_str))
        .or_else(|| response.pointer("/data/jpeg").and_then(Value::as_str));
    let jpeg_b64 = encoded.ok_or("E_SCREEN_CAPTURE_FAILED")?;
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD.decode(jpeg_b64).map_err(|_| "E_SCREEN_CAPTURE_FAILED")?;
    if bytes.is_empty() || bytes.len() > gh_protocol::MAX_SCREENSHOT_SIZE || !bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return Err("E_SCREEN_CAPTURE_FAILED".into());
    }
    let digest = gh_protocol::sha256_hex(&bytes);
    let client = crate::transport::connect::build_controller_http_client(cfg).map_err(|e| e.to_string())?;
    let url = format!("{}/api/upload", cfg.server.trim_end_matches('/'));
    let response = client.post(url)
        .bearer_auth(&ticket.token)
        .header("X-GhostHand-Task", task_id)
        .header("X-GhostHand-Upload", upload_id)
        .header(reqwest::header::CONTENT_TYPE, "image/jpeg")
        .header(reqwest::header::CONTENT_LENGTH, bytes.len().to_string())
        .body(bytes)
        .send().await.map_err(|_| "E_UPLOAD")?;
    let status = response.status();
    let body: Value = response.json().await.map_err(|_| "E_UPLOAD")?;
    if !status.is_success() { return Err(body.get("error").and_then(Value::as_str).unwrap_or("E_UPLOAD").to_owned()); }
    let attachment_id = body.get("attachment_id").or_else(|| body.get("id")).and_then(Value::as_str).filter(|v| !v.is_empty()).ok_or("E_UPLOAD")?.to_owned();
    Ok((attachment_id.clone(), json!({"attachment_id": attachment_id, "mime": "image/jpeg", "size": body.get("size").cloned().unwrap_or(json!(0)), "sha256": body.get("sha256").cloned().unwrap_or(json!(digest))})))
}

/// Allocate a fresh upload identity for every task generation. The request id
/// and task id are both included so a late result cannot mutate a replacement
/// task that happens to reuse the same task id.
pub fn new_upload_ids(task_id: &str) -> (String, String) {
    let request_id = gh_protocol::new_id();
    let mut digest = Sha256::new();
    // The request id is part of the upload identity so a late result from a
    // cancelled generation cannot match a new task with the same task id.
    digest.update(b"ghosthand-upload-v2\0");
    digest.update(task_id.as_bytes());
    digest.update(b"\0");
    digest.update(request_id.as_bytes());
    let hash = digest.finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&hash[..16]);
    (request_id, gh_protocol::encode_ulid_bytes(bytes))
}
/// 截图上传票据等待端类型别名，预留给异步上传流程等待服务端下发 `UploadTicket`。
#[allow(dead_code)]
pub type UploadTicketWaiter = oneshot::Receiver<UploadTicketPayload>;

fn runtime_memory_cpu() -> (Option<f64>, Value) {
    #[cfg(target_os = "linux")]
    {
        let memory = std::fs::read_to_string("/proc/self/status").ok().and_then(|raw| {
            raw.lines().find_map(|line| line.strip_prefix("VmRSS:").and_then(|v| v.split_whitespace().next()).and_then(|v| v.parse::<u64>().ok()).map(|kb| json!({"rss_bytes": kb * 1024})))
        }).unwrap_or_else(|| json!({"rss_bytes": null}));
        let cpu = std::fs::read_to_string("/proc/loadavg").ok().and_then(|raw| raw.split_whitespace().next().and_then(|v| v.parse::<f64>().ok())).map(|load| (load * 100.0).clamp(0.0, 100.0));
        (cpu, memory)
    }
    #[cfg(not(target_os = "linux"))]
    { (None, json!({"rss_bytes": null})) }
}

fn disk_status() -> Value {
    #[cfg(windows)]
    {
        let output = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", "Get-PSDrive -PSProvider FileSystem | Select-Object Name,Used,Free | ConvertTo-Json -Compress"])
            .output();
        let parsed = output.ok().and_then(|o| serde_json::from_slice::<Value>(&o.stdout).ok());
        let rows = parsed.map(|v| if v.is_array() { v } else { Value::Array(vec![v]) }).unwrap_or_else(|| Value::Array(vec![]));
        rows.as_array().map(|items| Value::Array(items.iter().filter_map(|row| {
            let name = row.get("Name")?.as_str()?;
            let used = row.get("Used").and_then(Value::as_u64).unwrap_or(0);
            let free = row.get("Free").and_then(Value::as_u64).unwrap_or(0);
            Some(json!({"path": format!("{}:\\", name), "total_bytes": used.saturating_add(free), "free_bytes": free, "available": true}))
        }).collect())).unwrap_or_else(|| Value::Array(vec![]))
    }
    #[cfg(not(windows))]
    {
        let output = std::process::Command::new("df").args(["-P", "-B1", "/"]).output();
        let row = output.ok().and_then(|o| String::from_utf8(o.stdout).ok()).and_then(|s| s.lines().last().map(str::to_owned));
        if let Some(line) = row {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() >= 5 {
                if let (Ok(total), Ok(used), Ok(free)) = (cols[1].parse::<u64>(), cols[2].parse::<u64>(), cols[3].parse::<u64>()) {
                    return json!([{"path":"/", "total_bytes":total, "used_bytes":used, "free_bytes":free, "available":true}]);
                }
            }
        }
        json!([{"path":"/", "total_bytes":null, "free_bytes":null, "available":false}])
    }
}

fn network_addresses() -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("8.8.8.8:80").is_ok() { if let Ok(addr) = sock.local_addr() { out.push(addr.ip().to_string()); } }
    }
    if let Ok(sock) = std::net::UdpSocket::bind("[::]:0") {
        if sock.connect("[2001:4860:4860::8888]:80").is_ok() { if let Ok(addr) = sock.local_addr() { out.push(addr.ip().to_string()); } }
    }
    out.sort(); out.dedup(); out
}

/// 根据当前平台、音频运行时与原生 Helper/APK 实时快照构建 `CapabilitiesReport`。
pub fn capabilities(
    platform: &Platform,
    audio: bool,
    has_battery: bool,
    interactive: bool,
    native: &NativeHelperSnapshot,
) -> CapabilitiesReport {
    let mut capabilities = vec![];
    let mut add_cap = |id: &str, lane| {
        capabilities.push(Capability {
            id: id.into(),
            lane,
            version: 1,
            disabled_by_default: false,
            params_schema: to_raw_value(&json!({"type":"object","properties":{}})).unwrap(),
        })
    };
    add_cap("device.info", Lane::Bg);
    if has_battery {
        add_cap("device.battery", Lane::Bg);
    }
    add_cap(BRAIN_TASK_CAPABILITY, Lane::Ui);

    let mut tools = vec![];
    let mut add_tool = |name: &str, risk: &str, description: &str, props: Value, required: &[&str]| {
        tools.push(MCPTool {
            name: name.into(),
            description: description.into(),
            risk_level: risk.into(),
            input_schema: to_raw_value(&json!({
                "type": "object",
                "properties": props,
                "required": required,
                "additionalProperties": false
            }))
            .unwrap(),
        });
    };

    // 1. 通用只读状态工具。
                add_tool(
        TOOL_STATUS,
        "read_only",
        "读取节点平台、架构和电池状态",
        json!({}),
        &[],
    );

    // 2. Windows/Linux Core 本地文件系统、进程、命令行与脚本工具（schema 与 manifest 和 tool_exec 严格一致）。
    if matches!(platform, Platform::Windows | Platform::Linux) {
        add_tool(
            TOOL_FS_LIST,
            "read_only",
            "列出目录中的文件与子目录（支持 glob 与递归）",
            json!({
                "path":{"type":"string"},
                "pattern":{"type":"string"},
                "recursive":{"type":"boolean"},
                "limit":{"type":"integer","minimum":1,"maximum":500}
            }),
            &["path"],
        );
        add_tool(
            TOOL_FS_READ,
            "read_only",
            "按行区间或字节上限分段读取文本文件内容",
            json!({
                "path":{"type":"string"},
                "offset_line":{"type":"integer","minimum":1},
                "max_lines":{"type":"integer","minimum":1,"maximum":1000},
                "max_bytes":{"type":"integer","minimum":1,"maximum":65536}
            }),
            &["path"],
        );
        add_tool(
            TOOL_FS_WRITE,
            "high_risk",
            "原子写入文本文件（需审批）",
            json!({
                "path":{"type":"string"},
                "content":{"type":"string"},
                "append":{"type":"boolean"},
                "create_only":{"type":"boolean"},
                "mode":{"type":"string","enum":["overwrite","append","create_new"]}
            }),
            &["path", "content"],
        );
        add_tool(
            TOOL_PROCESSES,
            "read_only",
            "列出当前运行的结构化系统进程",
            json!({
                "filter":{"type":"string"},
                "sort_by":{"type":"string","enum":["cpu","memory","pid","name"]},
                "limit":{"type":"integer","minimum":1,"maximum":300}
            }),
            &[],
        );
        add_tool(
            TOOL_PROCESS_MANAGE,
            "high_risk",
            "管理系统进程或查询/启停系统服务",
            json!({
                "action":{"type":"string","enum":["kill","kill_tree","terminate","service_status","service_start","service_stop","service_restart","start","stop","restart"]},
                "pid":{"type":"integer","minimum":1},
                "name":{"type":"string"}
            }),
            &["action"],
        );
        add_tool(
            TOOL_SHELL_EXEC,
            "high_risk",
            "在受限工作目录执行单条命令（需审批）",
            json!({
                "command":{"type":"string"},
                "shell":{"type":"string"},
                "cwd":{"type":"string"},
                "timeout_sec":{"type":"integer","minimum":1,"maximum":300},
                "run_as":{"type":"string"}
            }),
            &["command"],
        );
        add_tool(
            TOOL_SCRIPT_RUN,
            "high_risk",
            "执行受信任脚本内容或脚本文件（需审批）",
            json!({
                "content":{"type":"string"},
                "script":{"type":"string"},
                "path":{"type":"string"},
                "interpreter":{"type":"string"},
                "args":{"type":"array","items":{"type":"string"}},
                "cwd":{"type":"string"},
                "keep_file":{"type":"boolean"},
                "timeout_sec":{"type":"integer","minimum":1,"maximum":300}
            }),
            &[],
        );
    }

    // 3. 语音与音乐工具（本地交互模式或原生 Helper/APK 声明 `audio_ready` 时可用）。
    let native_ready = native.helper_state == "ready";
    let local_playback = cfg!(windows) && platform == &Platform::Windows && interactive;
    let can_playback = local_playback || (native_ready && native.audio_ready);

    if matches!(platform, Platform::Windows | Platform::Android) {
        add_tool(
            TOOL_TTS_VOICES,
            "read_only",
            "列出内置语音",
            json!({"locale":{"type":"string"}}),
            &[],
        );
        if can_playback {
            add_tool(
                TOOL_TTS_SPEAK,
                "interactive",
                "朗读文本、文件或剪贴板内容（最多 50000 字，支持 Markdown 清理与音频导出）",
                json!({
                    "text":{"type":"string","minLength":1,"maxLength":50000},
                    "file_path":{"type":"string"},
                    "from_clipboard":{"type":"boolean"},
                    "title":{"type":"string","maxLength":200},
                    "voice":{"type":"string"},"rate":{"type":"string"},"pitch":{"type":"string"},
                    "volume_pct":{"type":"integer","minimum":0,"maximum":100},
                    "clean_markdown":{"type":"boolean"},
                    "save_audio_path":{"type":"string"},
                    "marquee_mode":{"type":"string","enum":["flash_then_banner","full","banner_only","silent"]},
                    "music_policy":{"type":"string","enum":["pause","duck","keep"]},
                    "style_preset":{"type":"string","enum":["default","poetry","document","news"]}
                }),
                &[],
            );
            add_tool(
                TOOL_TTS_CONTROL,
                "interactive",
                "控制朗读状态、前后分块、进度、音量与字幕模式",
                json!({
                    "action":{"type":"string","enum":["status","pause","resume","stop","seek","next","next_chunk","prev","prev_chunk","volume","marquee"]},
                    "position_ms":{"type":"integer","minimum":0},
                    "volume_pct":{"type":"integer","minimum":0,"maximum":100},
                    "marquee_mode":{"type":"string","enum":["flash_then_banner","full","banner_only","silent"]}
                }),
                &["action"],
            );
        }
    }

    if audio {
        add_tool(
            TOOL_MUSIC_SEARCH,
            "read_only",
            "搜索歌曲，返回当前任务可用的 track_id",
            json!({
                "keyword":{"type":"string","maxLength":200},
                "platform":{"type":"string","enum":["all","wy","tx","kg","kw","mg"]},
                "page":{"type":"integer","minimum":1,"maximum":20},
                "limit":{"type":"integer","minimum":1,"maximum":30}
            }),
            &["keyword"],
        );
        add_tool(
            TOOL_MUSIC_DOWNLOAD,
            "interactive",
            "下载指定曲目到本地音乐库",
            json!({"track_id":{"type":"string"},"quality":{"type":"string"}}),
            &["track_id"],
        );
        if can_playback {
            add_tool(
                TOOL_MUSIC_PLAY,
                "interactive",
                "播放本任务搜索得到的曲目",
                json!({
                    "track_id":{"type":"string"},"quality":{"type":"string"},
                    "volume_pct":{"type":"integer","minimum":0,"maximum":100}
                }),
                &["track_id"],
            );
            add_tool(
                TOOL_MUSIC_CONTROL,
                "interactive",
                "控制音乐播放或读取进度",
                json!({
                    "action":{"type":"string","enum":["status","pause","resume","stop","seek","volume"]},
                    "position_ms":{"type":"integer","minimum":0},
                    "volume_pct":{"type":"integer","minimum":0,"maximum":100}
                }),
                &["action"],
            );
        }
    }

    // 4. 仅当原生 Helper/APK 真正注册就绪且声明支持对应工具时才上报桌面/无障碍/浏览器工具，绝不虚报（Doc 08 §8）。
    if native_ready {
        let mut add_native_tool =
            |name: &str, risk: &str, description: &str, props: Value, required: &[&str]| {
                if native.supports_tool(name) {
                    add_tool(name, risk, description, props, required);
                }
            };

        add_native_tool(
            TOOL_INSPECT,
            "read_only",
            "读取当前界面的无障碍控件树",
            json!({"window_id":{"type":"string"},"max_depth":{"type":"integer"},"interactive_only":{"type":"boolean"},"filter_text":{"type":"string"}}),
            &[],
        );
        add_native_tool(
            TOOL_OBSERVE,
            "read_only",
            "截取当前屏幕画面供视觉分析",
            json!({"window_id":{"type":"string"},"quality":{"type":"integer"},"annotate":{"type":"boolean"},"window_only":{"type":"boolean"},"monitor":{"type":"integer"}}),
            &[],
        );
        add_native_tool(
            TOOL_CLICK,
            "interactive",
            "点击指定坐标或控件元素",
            json!({"x":{"type":"number"},"y":{"type":"number"},"element_id":{"type":"string"},"button":{"type":"string"},"double":{"type":"boolean"},"double_click":{"type":"boolean"},"hover_only":{"type":"boolean"},"modifiers":{"type":"array","items":{"type":"string"}}}),
            &[],
        );
        add_native_tool(
            TOOL_INPUT,
            "interactive",
            "在当前焦点或目标控件输入文本",
            json!({"text":{"type":"string"},"element_id":{"type":"string"},"mode":{"type":"string"},"clear_first":{"type":"boolean"},"submit":{"type":"boolean"}}),
            &["text"],
        );
        add_native_tool(
            TOOL_KEY,
            "interactive",
            "发送快捷键或按键事件",
            json!({"key":{"type":"string"},"keys":{"type":"array","items":{"type":"string"}},"repeat":{"type":"integer"},"modifiers":{"type":"array","items":{"type":"string"}}}),
            &[],
        );
        add_native_tool(
            TOOL_SCROLL,
            "interactive",
            "在界面执行滚动或滑动手势",
            json!({"direction":{"type":"string"},"amount":{"type":"integer"},"distance":{"type":"integer"},"x":{"type":"number"},"y":{"type":"number"},"from_xy":{"type":"array","items":{"type":"number"}},"to_xy":{"type":"array","items":{"type":"number"}}}),
            &[],
        );
        add_native_tool(
            TOOL_WAIT,
            "read_only",
            "等待特定界面元素出现或消失",
            json!({"text":{"type":"string"},"text_contains":{"type":"string"},"window_title_contains":{"type":"string"},"role":{"type":"string"},"state":{"type":"string"},"element_id":{"type":"string"},"timeout_ms":{"type":"integer"}}),
            &[],
        );
        add_native_tool(
            TOOL_LAUNCH,
            "interactive",
            "启动指定桌面或移动应用",
            json!({"name_or_path":{"type":"string"},"target":{"type":"string"},"app":{"type":"string"},"args":{"type":"array","items":{"type":"string"}},"cwd":{"type":"string"},"run_as_admin":{"type":"boolean"}}),
            &[],
        );
        add_native_tool(
            TOOL_CLIPBOARD,
            "interactive",
            "读取或写入系统剪贴板文本",
            json!({"action":{"type":"string","enum":["get","set","clear"]},"text":{"type":"string"}}),
            &["action"],
        );
        add_native_tool(
            TOOL_POWER_SCREEN,
            "high_risk",
            "控制设备锁屏、亮屏或电源动作",
            json!({"action":{"type":"string","enum":["wake","keep_awake","screen_off","lock_workstation"]},"duration_sec":{"type":"integer","minimum":1,"maximum":3600}}),
            &["action"],
        );

        if platform == &Platform::Android {
            add_native_tool(TOOL_FS_LIST, "read_only", "列出 Android 应用授权目录", json!({"path":{"type":"string"},"pattern":{"type":"string"},"recursive":{"type":"boolean"},"limit":{"type":"integer","minimum":1,"maximum":500}}), &["path"]);
            add_native_tool(TOOL_FS_READ, "read_only", "按行读取 Android 应用授权目录中的文本文件", json!({"path":{"type":"string"},"offset_line":{"type":"integer","minimum":1},"max_lines":{"type":"integer","minimum":1,"maximum":1000},"max_bytes":{"type":"integer","maximum":65536},"offset":{"type":"integer","minimum":0}}), &["path"]);
            add_native_tool(TOOL_FS_WRITE, "high_risk", "写入 Android 应用授权目录中的文件", json!({"path":{"type":"string"},"content":{"type":"string"},"append":{"type":"boolean"},"create_only":{"type":"boolean"}}), &["path","content"]);
            add_native_tool(TOOL_SHELL_EXEC, "high_risk", "执行 Android 白名单命令", json!({"command":{"type":"string"},"shell":{"type":"string"},"cwd":{"type":"string"},"timeout_sec":{"type":"integer","minimum":1,"maximum":60},"run_as":{"type":"string","enum":["current"]}}), &["command"]);
            add_native_tool(TOOL_SCRIPT_RUN, "high_risk", "执行 Android 白名单脚本", json!({"content":{"type":"string"},"script":{"type":"string"},"cwd":{"type":"string"},"timeout_sec":{"type":"integer","minimum":1,"maximum":60},"run_as":{"type":"string","enum":["current"]}}), &[]);
            add_native_tool(TOOL_PROCESSES, "read_only", "读取 Android 可见进程列表", json!({"limit":{"type":"integer","minimum":1,"maximum":300}}), &[]);
            add_native_tool(TOOL_PROCESS_MANAGE, "high_risk", "管理 Android 进程（受系统权限限制）", json!({"action":{"type":"string"},"pid":{"type":"integer"}}), &["action"]);
        }

        if platform == &Platform::Windows {
            add_native_tool(
                TOOL_WINDOWS,
                "read_only",
                "列出桌面顶层窗口列表",
                json!({"filter":{"type":"string"},"include_minimized":{"type":"boolean"}}),
                &[],
            );
            add_native_tool(
                TOOL_WINDOW_CONTROL,
                "interactive",
                "聚焦、最小化、最大化或关闭指定窗口",
                json!({"window_id":{"type":"string"},"title_contains":{"type":"string"},"process_name":{"type":"string"},"action":{"type":"string"},"bounds":{"type":"object"}}),
                &["action"],
            );
            add_native_tool(
                TOOL_TERMINAL_OPEN,
                "interactive",
                "在桌面会话中打开交互式终端",
                json!({"shell":{"type":"string"},"command":{"type":"string"},"cwd":{"type":"string"},"title":{"type":"string"}}),
                &[],
            );
            add_native_tool(
                TOOL_BROWSER_EXT_MANAGE,
                "high_risk",
                "安装、卸载或查询桌面浏览器扩展状态",
                json!({
                    "action":{"type":"string","enum":["status","install","uninstall","remove","open_management","close_management"]},
                    "browser":{"type":"string"},
                    "extension_dir":{"type":"string"},
                    "manifest_path":{"type":"string"},
                    "install_token":{"type":"string"}
                }),
                &["action"],
            );
            if native.browser_bridge_ready {
                add_native_tool(
                    TOOL_BROWSER_TABS,
                    "interactive",
                    "列出当前浏览器打开的标签页",
                    json!({
                        "action":{"type":"string","enum":["list","activate","open","close","navigate","reload","back","forward"]},
                        "browser":{"type":"string"},
                        "tab_id":{"type":"integer"},
                        "target":{"type":"string","maxLength":64},
                        "request_id":{"type":"string","maxLength":128},
                        "url":{"type":"string","maxLength":4096},
                        "title_contains":{"type":"string"},
                        "url_contains":{"type":"string"},
                        "index":{"type":"integer"},
                        "new_tab":{"type":"boolean"},
                        "wait_complete":{"type":"boolean"},
                        "timeout_ms":{"type":"integer","minimum":100,"maximum":30000}
                    }),
                    &[],
                );
                add_native_tool(
                    TOOL_BROWSER_INSPECT,
                    "read_only",
                    "读取浏览器标签页 DOM 摘要",
                    json!({
                        "browser":{"type":"string"},
                        "tab_id":{"type":"integer"},
                        "target":{"type":"string","maxLength":64},
                        "request_id":{"type":"string","maxLength":128},
                        "selector":{"type":"string","maxLength":512},
                        "max_depth":{"type":"integer","minimum":1,"maximum":8},
                        "max_results":{"type":"integer","minimum":1,"maximum":100}
                    }),
                    &[],
                );
                add_native_tool(
                    TOOL_BROWSER_ACT,
                    "interactive",
                    "在浏览器页面执行点击、输入或导航动作",
                    json!({
                        "browser":{"type":"string"},
                        "tab_id":{"type":"integer"},
                        "target":{"type":"string","maxLength":64},
                        "request_id":{"type":"string","maxLength":128},
                        "navigation_generation":{"type":"integer"},
                        "element_id":{"type":"string","maxLength":32},
                        "action":{"type":"string","enum":["click","input","scroll","navigate","reload","back","forward","wait","screenshot","batch"]},
                        "selector":{"type":"string","maxLength":512},
                        "value":{"type":"string","maxLength":8192},
                        "url":{"type":"string","maxLength":4096},
                        "distance":{"type":"integer","minimum":-5000,"maximum":5000}
                    }),
                    &["action"],
                );
                if native.supports_tool(gh_protocol::TOOL_BROWSER_EVAL) {
                    add_native_tool(
                        gh_protocol::TOOL_BROWSER_EVAL,
                        "system",
                        "经独立审批后在指定标签页执行受限脚本",
                        json!({
                            "browser":{"type":"string"},
                            "tab_id":{"type":"integer"},
                            "target":{"type":"string","maxLength":64},
                            "request_id":{"type":"string","maxLength":128},
                            "navigation_generation":{"type":"integer"},
                            "frame_id":{"type":"integer"},
                            "script":{"type":"string","minLength":1,"maxLength":32768},
                            "args":{"type":"array"}
                        }),
                        &["script"],
                    );
                }
            }
        }
    }

    // 5. 构建真实可读取的 MCP 设备资源列表（与原生客户端实际方法清单一致）。
    let mut resources = vec![MCPResource {
        uri: "ghosthand://device/status".into(),
        name: "device_status".into(),
        mime_type: "application/json".into(),
    }];
    if audio {
        resources.push(MCPResource {
            uri: "ghosthand://device/audio".into(),
            name: "device_audio".into(),
            mime_type: "application/json".into(),
        });
    }
    if matches!(platform, Platform::Windows | Platform::Linux) {
        resources.push(MCPResource {
            uri: "ghosthand://device/processes".into(),
            name: "device_processes".into(),
            mime_type: "application/json".into(),
        });
    }
    if native_ready {
        if native.supports_tool(TOOL_OBSERVE) {
            resources.push(MCPResource {
                uri: "ghosthand://device/desktop".into(),
                name: "device_desktop".into(),
                mime_type: "image/jpeg".into(),
            });
        }
        if native.supports_tool(TOOL_CLIPBOARD) {
            resources.push(MCPResource {
                uri: "ghosthand://device/clipboard".into(),
                name: "device_clipboard".into(),
                mime_type: "text/plain".into(),
            });
        }
        if platform == &Platform::Windows && native.supports_tool(TOOL_WINDOWS) {
            resources.push(MCPResource {
                uri: "ghosthand://device/windows".into(),
                name: "device_windows".into(),
                mime_type: "application/json".into(),
            });
        }
    }

    let report = CapsReportPayload {
        capabilities,
        tools,
        flows_cached: vec![],
        resources,
    };
    let hash_seed = serde_json::to_vec(&json!({
        "platform": platform.as_str(),
        "helper_state": native.helper_state,
        "browser_bridge_ready": native.browser_bridge_ready,
        "tools": report.tools.iter().map(|t| &t.name).collect::<Vec<_>>(),
        "resources": report.resources.iter().map(|r| &r.uri).collect::<Vec<_>>(),
    }))
    .unwrap_or_default();

    CapabilitiesReport {
        hash: sha256_hex(&hash_seed),
        report,
    }
}

/// 构造标准化的 `TaskResultPayload` 任务结果载荷。
pub fn outcome(
    id: String,
    state: TaskState,
    error_code: Option<ErrorCode>,
    data: Option<Value>,
) -> TaskResultPayload {
    TaskResultPayload {
        task_id: id,
        state,
        error_code,
        result: data.and_then(|v| to_raw_value(&v).ok()),
        attachment_id: String::new(),
    }
}

/// 校验并登记控制端下发的任务指派（区分后台即时任务与交互式 `brain.react` 任务）。
pub fn assign(
    tasks: &TaskInventory,
    platform: &Platform,
    a: TaskAssignment,
) -> Option<TaskResultPayload> {
    let id = a.task_id;
    if a.expires_at <= now_unix_ms() {
        return Some(outcome(
            id,
            TaskState::Expired,
            Some(ErrorCode::Timeout),
            None,
        ));
    }
    match (a.capability.as_str(), a.lane) {
        (BRAIN_TASK_CAPABILITY, Lane::Ui) => {
            if tasks.deadline(&id).is_some() {
                return None;
            }
            if tasks.list().len() >= 32 {
                return Some(outcome(id, TaskState::Failed, Some(ErrorCode::Busy), None));
            }
            tasks.begin(&id, a.expires_at);
            None
        }
        ("device.info" | "device.battery", Lane::Bg) => {
            let value = status(platform, CORE_VERSION);
            if a.capability == "device.battery" && value["device"]["battery"].is_null() {
                Some(outcome(
                    id,
                    TaskState::Failed,
                    Some(ErrorCode::CapUnsupported),
                    None,
                ))
            } else {
                Some(outcome(id, TaskState::Succeeded, None, Some(value)))
            }
        }
        ("screen.capture", Lane::Ui) => {
            if tasks.deadline(&id).is_some() {
                None
            } else if tasks.list().len() >= 32 {
                Some(outcome(id, TaskState::Failed, Some(ErrorCode::Busy), None))
            } else {
                tasks.begin(&id, a.expires_at);
                None
            }
        }
        _ => Some(outcome(
            id,
            TaskState::Failed,
            Some(ErrorCode::CapUnsupported),
            None,
        )),
    }
}

/// 构造失败的 `MCPResult` 工具响应帧。
pub fn failed(call: &MCPCall, error: &str) -> MCPResult {
    MCPResult {
        task_id: call.task_id.clone(),
        call_id: call.call_id.clone(),
        data: None,
        attachment_id: String::new(),
        error: error.into(),
    }
}

/// 执行控制端下发的单次 `MCPCall`：路由至 Core 本地工具、音频/TTS 引擎或原生 Helper/APK IPC。
pub async fn tool_call(
    audio: &Arc<CoreAudioRuntime>,
    config: &crate::config::CoreConfig,
    native: &Arc<NativeHelperBridge>,
    call: &MCPCall,
    caps: &CapabilitiesReport,
    tasks: Option<&TaskInventory>,
) -> MCPResult {
    if let Err(e) = validate_mcp_call(&audio.platform, call) {
        return e;
    }
    let Some(tool) = caps.report.tools.iter().find(|t| t.name == call.tool_name) else {
        return failed(call, "E_CAP_UNSUPPORTED");
    };
    let Ok(Value::Object(args)) = serde_json::from_str::<Value>(call.arguments.get()) else {
        return failed(call, "E_TOOL_ARGUMENTS");
    };
    let schema: Value = serde_json::from_str(tool.input_schema.get()).expect("local schema");
    if args
        .keys()
        .any(|key| schema["properties"].get(key).is_none())
    {
        return failed(call, "E_TOOL_ARGUMENTS");
    }

    let local_playback = cfg!(windows) && audio.platform == Platform::Windows && !config.service_mode;

    // 浏览器状态变更必须先取得独立审批：`browser.act`/`browser.eval` 始终需要审批，
    // `browser.tabs` 仅在 `activate`/`open`/`close`/`navigate` 这类变更动作时需要。
    let browser_mutation = match call.tool_name.as_str() {
        gh_protocol::TOOL_BROWSER_EVAL | TOOL_BROWSER_ACT => true,
        TOOL_BROWSER_TABS => args
            .get("action")
            .and_then(Value::as_str)
            .map(|action| !action.eq_ignore_ascii_case("list"))
            .unwrap_or(false),
        _ => false,
    };
    if browser_mutation && !call.approved {
        return failed(call, "E_APPROVAL_REQUIRED");
    }
    if call.tool_name == gh_protocol::TOOL_BROWSER_EVAL
        && args.get("script").and_then(Value::as_str).map_or(true, |s| s.len() > 32 * 1024)
    {
        return failed(call, "E_TOOL_ARGUMENTS");
    }
    let android_native_tool = audio.platform == Platform::Android && matches!(call.tool_name.as_str(), TOOL_FS_LIST | TOOL_FS_READ | TOOL_FS_WRITE | TOOL_SHELL_EXEC | TOOL_SCRIPT_RUN | TOOL_PROCESSES | TOOL_PROCESS_MANAGE);
    if android_native_tool {
        if !call.approved && matches!(call.tool_name.as_str(), TOOL_FS_WRITE | TOOL_SHELL_EXEC | TOOL_SCRIPT_RUN | TOOL_PROCESS_MANAGE) { return failed(call, "E_APPROVAL_REQUIRED"); }
        let payload = json!({"call_id": call.call_id, "task_id": call.task_id, "tool_name": call.tool_name, "arguments": Value::Object(args), "approved": call.approved});
        let data = match native.call_method("mcp.call", payload, Duration::from_secs(30)).await { Ok(v) => v, Err(e) => return failed(call, &e) };
        let mut reply = failed(call, ""); reply.data = to_raw_value(&data).ok(); return reply;
    }
    let data = match call.tool_name.as_str() {
        TOOL_STATUS => {
            let mut res = build_status_result(call, &audio.platform, CORE_VERSION, tasks);
            if matches!(audio.platform, Platform::Android | Platform::Windows)
                && native.supports_tool(TOOL_STATUS)
            {
                let payload = json!({"call_id": call.call_id, "task_id": call.task_id, "tool_name": TOOL_STATUS, "arguments": Value::Object(args), "approved": call.approved});
                let mut value = res
                    .data
                    .as_ref()
                    .and_then(|raw| serde_json::from_str::<Value>(raw.get()).ok())
                    .unwrap_or_else(|| status_with_tasks(&audio.platform, CORE_VERSION, tasks));
                value = match native
                    .call_method("mcp.call", payload, Duration::from_secs(15))
                    .await
                {
                    Ok(data) => merge_native_status(value, data),
                    Err(error) => append_status_error(value, format!("helper:{error}")),
                };
                res.data = to_raw_value(&value).ok();
            }
            let snap = native.snapshot();
            if let Some(raw) = &res.data {
                if let Ok(mut val) = serde_json::from_str::<Value>(raw.get()) {
                    if let Some(device) = val.get_mut("device").and_then(Value::as_object_mut) {
                        let missing_desktop = device
                            .get("desktop_state")
                            .map_or(true, |value| {
                                value.is_null() || value.as_str() == Some("")
                            });
                        if missing_desktop && !snap.desktop_state.is_empty() {
                            device.insert("desktop_state".into(), json!(snap.desktop_state));
                        }
                        let permissions = device
                            .entry("helper_permissions")
                            .or_insert_with(|| json!({}));
                        if let Some(permissions) = permissions.as_object_mut() {
                            permissions.insert("helper_state".into(), json!(snap.helper_state));
                            permissions.insert(
                                "browser_bridge_ready".into(),
                                json!(snap.browser_bridge_ready),
                            );
                        }
                    }
                    res.data = to_raw_value(&val).ok();
                }
            }
            return res;
        }
        TOOL_TTS_VOICES => {
            let cfg = audio.tts.settings();
            json!({
                "voice": cfg.voice,
                "rate": cfg.rate,
                "pitch": cfg.pitch,
                "volume_pct": cfg.volume_pct,
                "voices": audio.tts.list_voices(args.get("locale").and_then(Value::as_str).unwrap_or("zh-CN"))
            })
        }
        TOOL_TTS_SPEAK | TOOL_TTS_CONTROL => {
            if local_playback {
                #[cfg(windows)]
                {
                    let res = if call.tool_name == TOOL_TTS_SPEAK {
                        audio.speak(config, native, &Value::Object(args)).await
                    } else {
                        audio.speech_control(&Value::Object(args))
                    };
                    match res {
                        Ok(data) => data,
                        Err(e) => return failed(call, e),
                    }
                }
                #[cfg(not(windows))]
                {
                    return failed(call, "E_CAP_UNSUPPORTED");
                }
            } else {
                // 服务模式或 Android 平台：通过原生 IPC 交由有声桌面会话 Helper 或 APK 执行朗读。
                let payload = json!({
                    "call_id": call.call_id,
                    "task_id": call.task_id,
                    "tool_name": call.tool_name,
                    "arguments": Value::Object(args),
                });
                match native
                    .call_method("mcp.call", payload, Duration::from_secs(25))
                    .await
                {
                    Ok(v) => v,
                    Err(e) => return failed(call, &e),
                }
            }
        }
        TOOL_MUSIC_CONTROL | TOOL_MUSIC_SEARCH | TOOL_MUSIC_PLAY | TOOL_MUSIC_DOWNLOAD => {
            if !local_playback
                && matches!(call.tool_name.as_str(), TOOL_MUSIC_PLAY | TOOL_MUSIC_CONTROL)
                && native.snapshot().audio_ready
            {
                let payload = json!({
                    "call_id": call.call_id,
                    "task_id": call.task_id,
                    "tool_name": call.tool_name,
                    "arguments": Value::Object(args),
                });
                match native
                    .call_method("mcp.call", payload, Duration::from_secs(25))
                    .await
                {
                    Ok(v) => v,
                    Err(e) => return failed(call, &e),
                }
            } else {
                let value = audio
                    .handle_web_music_request(&json!({
                        "request_id": call.call_id,
                        "scope_id": format!("task_{}", call.task_id),
                        "action": call.tool_name,
                        "args": args
                    }))
                    .await;
                if value["ok"] != true {
                    return failed(call, value["error_code"].as_str().unwrap_or("E_INTERNAL"));
                }
                value["result"].clone()
            }
        }
        name if matches!(
            name,
            TOOL_FS_LIST
                | TOOL_FS_READ
                | TOOL_FS_WRITE
                | TOOL_PROCESSES
                | TOOL_PROCESS_MANAGE
                | TOOL_SHELL_EXEC
                | TOOL_SCRIPT_RUN
        ) || is_native_delegated_tool(name) =>
        {
            match execute_core_or_native_tool(call, &args, native).await {
                Ok(v) => v,
                Err(e) => return failed(call, &e),
            }
        }
        _ => return failed(call, "E_CAP_UNSUPPORTED"),
    };

    let mut reply = failed(call, "");
    reply.data = to_raw_value(&data).ok();
    reply
}
