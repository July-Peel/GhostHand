//! Core 能力报告生成与工具执行分派实现：按真实本地能力与原生 Helper/APK 桥接状态动态上报工具与资源（对齐 H02.1/H02.4）。

use std::sync::Arc;
use std::time::Duration;
use tokio::sync::oneshot;

use gh_protocol::{
    now_unix_ms, CapabilitiesReport, Capability, CapsReportPayload, ErrorCode, Lane,
    MCPCall, MCPResource, MCPResult, MCPTool, Platform, TaskAssignment, TaskResultPayload,
    TaskState, BRAIN_TASK_CAPABILITY, TOOL_BROWSER_ACT, TOOL_CLICK, TOOL_CLIPBOARD, TOOL_FS_LIST,
    TOOL_FS_MANAGE, TOOL_FS_READ, TOOL_FS_WRITE, TOOL_INPUT, TOOL_INSPECT, TOOL_KEY, TOOL_LAUNCH,
    TOOL_MUSIC_CONTROL, TOOL_MUSIC_DOWNLOAD, TOOL_MUSIC_PLAY, TOOL_MUSIC_SEARCH, TOOL_OBSERVE,
    TOOL_POWER_SCREEN, TOOL_PROCESSES, TOOL_PROCESS_MANAGE, TOOL_SCRIPT_RUN, TOOL_SCROLL,
    TOOL_SHELL_EXEC, TOOL_STATUS, TOOL_TTS_CONTROL, TOOL_TTS_SPEAK,
    TOOL_TTS_VOICES, TOOL_WAIT, UploadTicketPayload,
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

pub fn start_runtime_clock() {
    CORE_STARTED_AT.get_or_init(std::time::Instant::now);
}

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
        "logical_cpu_count": std::thread::available_parallelism().ok().map(|n| n.get()),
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
    for key in ["logical_cpu_count", "cpu_pct", "memory"] {
        if let Some(value) = native.get(key) {
            base[key] = value.clone();
            base["device"][key] = value.clone();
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
    if let Some(err) = response.get("error").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        return Err(err.to_owned());
    }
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
    upload_jpeg(cfg, task_id, request_id, upload_id, ticket, bytes).await
}

/// 使用控制端票据上传一帧 JPEG 并返回附件 ID 与上传元数据（Go `uploadScreenshot` 的 HTTP 部分）。
pub async fn upload_jpeg(
    cfg: &crate::config::CoreConfig,
    task_id: &str,
    request_id: &str,
    upload_id: &str,
    ticket: UploadTicketPayload,
    bytes: Vec<u8>,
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

/// 浏览器截图上传通道：由主循环持有，`tool_call` 在收到 `browser.act` 截图结果后
/// 经此通道请求控制端票据并上传 JPEG（对齐 Go `executeBrowserTool` 的 uploadScreenshot 闭环）。
#[derive(Clone)]
pub struct BrowserScreenshotUploader {
    tx: tokio::sync::mpsc::UnboundedSender<BrowserScreenshotUpload>,
}

/// 一次浏览器截图上传请求：携带原始工具调用与 Helper 返回的 `{jpeg:"data:image/jpeg;base64,..."}` 数据。
pub struct BrowserScreenshotUpload {
    pub call: MCPCall,
    pub data: Value,
    pub reply: oneshot::Sender<MCPResult>,
}

impl BrowserScreenshotUploader {
    pub fn new(tx: tokio::sync::mpsc::UnboundedSender<BrowserScreenshotUpload>) -> Self {
        Self { tx }
    }

    /// 请求上传浏览器截图并等待最终 `MCPResult`（含 attachment_id 与 {tab_id,url,title}）。
    pub async fn upload(&self, call: &MCPCall, data: Value) -> MCPResult {
        let (reply_tx, reply_rx) = oneshot::channel();
        let request = BrowserScreenshotUpload {
            call: call.clone(),
            data,
            reply: reply_tx,
        };
        if self.tx.send(request).is_err() {
            return failed(call, "E_UPLOAD");
        }
        reply_rx.await.unwrap_or_else(|_| failed(call, "E_UPLOAD"))
    }
}

/// 判定 `browser.act` 动作是否为截图动作（Go `browserScreenshot`）。
pub fn browser_screenshot_action(args: &Value) -> bool {
    matches!(
        args.get("action").and_then(Value::as_str),
        Some("screenshot_element" | "screenshot_tab")
    )
}

/// 从 Helper 返回的浏览器截图中提取 JPEG 字节（Go：校验 dataURL 前缀、base64、≤2MiB、FFD8FF）。
pub fn browser_screenshot_jpeg(data: &Value) -> Result<Vec<u8>, String> {
    let jpeg = data
        .get("jpeg")
        .or_else(|| data.get("image_base64"))
        .or_else(|| data.get("jpeg_base64"))
        .and_then(Value::as_str)
        .ok_or("E_SCREEN_CAPTURE_FAILED")?;
    let encoded = jpeg
        .strip_prefix("data:image/jpeg;base64,")
        .unwrap_or(jpeg);
    use base64::Engine;
    // Go `base64.StdEncoding.EncodedLen(MaxScreenshotSize)`：4*ceil(n/3)。
    if encoded.len() > (gh_protocol::MAX_SCREENSHOT_SIZE + 2) / 3 * 4 {
        return Err("E_SCREEN_CAPTURE_FAILED".into());
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|_| "E_SCREEN_CAPTURE_FAILED")?;
    if bytes.len() < 3 || bytes.len() > gh_protocol::MAX_SCREENSHOT_SIZE || !bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return Err("E_SCREEN_CAPTURE_FAILED".into());
    }
    Ok(bytes)
}

fn runtime_memory_cpu() -> (Option<f64>, Value) {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let rss = std::fs::read_to_string("/proc/self/status").ok().and_then(|raw| {
            raw.lines().find_map(|line| line.strip_prefix("VmRSS:")?
                .split_whitespace().next()?.parse::<u64>().ok()?.checked_mul(1024))
        });
        // Use process CPU time rather than converting system load averages to percentages.
        static PREVIOUS: std::sync::Mutex<Option<(std::time::Instant, f64)>> = std::sync::Mutex::new(None);
        let cpu = (|| {
            let mut last = PREVIOUS.lock().ok()?;
            let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
            // SAFETY: ts is an initialized, writable timespec valid for this call.
            if unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut ts) } != 0 { return None; }
            let now = std::time::Instant::now();
            let elapsed = ts.tv_sec as f64 + ts.tv_nsec as f64 / 1e9;
            let (at, prior) = last.replace((now, elapsed))?;
            let wall = now.duration_since(at).as_secs_f64();
            let cores = std::thread::available_parallelism().ok()?.get() as f64;
            (wall > 0.0 && elapsed >= prior).then(|| ((elapsed - prior) / wall / cores * 100.).min(100.))
        })();
        (cpu, json!({"rss_bytes": rss}))
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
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
    downloads_ready: bool,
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

    // 工具 schema、描述与风险级别一律取自与 Go `proto.DeviceTools` 逐字段对齐的 canonical
    // 清单（D018），杜绝两处手写 schema 漂移。
    let canonical = gh_protocol::canonical_external_tools();
    let mut add_canonical = |internal: &str| {
        let Some(spec) = canonical.iter().find(|spec| spec.internal_name == internal) else {
            return;
        };
        tools.push(MCPTool {
            name: spec.internal_name.to_owned(),
            description: spec.description.to_owned(),
            risk_level: spec.risk_level.to_owned(),
            input_schema: to_raw_value(&spec.base_schema).expect("canonical schema"),
        });
    };

    let native_ready = native.helper_state == "ready";
    // Go `capabilitiesReport`：Windows 全量 33 工具；Linux 仅 8 个本地工具；
    // Android 按 Helper 就绪与否上报 25/17 工具（root 集合含全部音频与本地执行工具）。
    match platform {
        Platform::Windows => {
            for spec in &canonical {
                if matches!(
                    spec.origin,
                    gh_protocol::CanonicalToolOrigin::Device
                        | gh_protocol::CanonicalToolOrigin::Browser
                        | gh_protocol::CanonicalToolOrigin::Audio
                ) {
                    add_canonical(spec.internal_name);
                }
            }
        }
        Platform::Linux => {
            for name in [
                TOOL_STATUS,
                TOOL_PROCESSES,
                TOOL_PROCESS_MANAGE,
                TOOL_SHELL_EXEC,
                TOOL_SCRIPT_RUN,
                TOOL_FS_LIST,
                TOOL_FS_READ,
                TOOL_FS_WRITE,
                TOOL_FS_MANAGE,
            ] {
                add_canonical(name);
            }
        }
        Platform::Android => {
            let mut names: Vec<&str> = vec![
                TOOL_MUSIC_SEARCH,
                TOOL_MUSIC_DOWNLOAD,
                TOOL_MUSIC_PLAY,
                TOOL_MUSIC_CONTROL,
                TOOL_TTS_SPEAK,
                TOOL_TTS_CONTROL,
                TOOL_TTS_VOICES,
                TOOL_STATUS,
                TOOL_SHELL_EXEC,
                TOOL_SCRIPT_RUN,
                TOOL_FS_LIST,
                TOOL_FS_READ,
                TOOL_FS_WRITE,
                TOOL_FS_MANAGE,
                TOOL_PROCESSES,
                TOOL_PROCESS_MANAGE,
                TOOL_POWER_SCREEN,
                TOOL_LAUNCH,
            ];
            if native_ready {
                names.extend_from_slice(&[
                    TOOL_INSPECT,
                    TOOL_OBSERVE,
                    TOOL_CLICK,
                    TOOL_INPUT,
                    TOOL_KEY,
                    TOOL_SCROLL,
                    TOOL_WAIT,
                    TOOL_CLIPBOARD,
                ]);
            }
            for name in names {
                add_canonical(name);
            }
        }
        Platform::Unknown => {
            add_canonical(TOOL_STATUS);
        }
    }
    let can_play = (platform == &Platform::Windows && interactive) || (native_ready && native.audio_ready);
    tools.retain(|tool| {
        let name = tool.name.as_str();
        if super::dispatch::is_audio_tool(name) {
            if name == TOOL_MUSIC_DOWNLOAD && !downloads_ready {
                return false;
            }
            return audio
                && (can_play
                    || matches!(
                        name,
                        TOOL_MUSIC_SEARCH | TOOL_MUSIC_DOWNLOAD | TOOL_TTS_VOICES
                    ));
        }
        if is_native_delegated_tool(name) {
            // Windows 节点在线即常驻对外暴露全部 Windows 桌面、窗口、终端与浏览器扩展 MCP 工具，
            // 避免因锁屏或 Helper 重连竞态导致外部 MCP 客户端在 tools/list 中丢失工具；
            // 真正调用时若 Helper 未就绪或桌面锁定，再返回清晰错误码（如 E_DESKTOP_LOCKED / E_HELPER_UNAVAILABLE）。
            if platform == &Platform::Windows {
                return true;
            }
            // 新版 Android APK 会在握手中按 Root 优先、无障碍兜底真实声明 `supported_tools`，
            // 仅在旧版未上报 `supported_tools` 时才沿用 `accessibility_ready` 兜底门控。
            if platform == &Platform::Android
                && name != TOOL_POWER_SCREEN
                && native.supported_tools.is_empty()
                && !native.accessibility_ready
            {
                return false;
            }
            return native.supports_tool(name);
        }
        true
    });

    // 设备资源清单与 Go `DeviceResources`/`LinuxResources`/`AndroidResources` 一一对应。
    let resource = |suffix: &str| {
        let spec = gh_protocol::CANONICAL_DEVICE_RESOURCES
            .iter()
            .find(|spec| spec.suffix == suffix)
            .expect("canonical resource");
        MCPResource {
            uri: format!("ghosthand://device/{}", spec.suffix),
            name: spec.name.to_owned(),
            mime_type: spec.mime_type.to_owned(),
        }
    };
    let mut resources: Vec<MCPResource> = match platform {
        Platform::Windows => ["audio", "status", "desktop", "windows", "processes", "clipboard"]
            .iter()
            .map(|suffix| resource(suffix))
            .collect(),
        Platform::Linux => ["status", "processes"].iter().map(|s| resource(s)).collect(),
        Platform::Android => {
            if native_ready {
                ["audio", "status", "desktop", "processes", "clipboard"]
                    .iter()
                    .map(|s| resource(s))
                    .collect()
            } else {
                ["audio", "status", "processes"]
                    .iter()
                    .map(|s| resource(s))
                    .collect()
            }
        }
        Platform::Unknown => vec![resource("status")],
    };

    resources.retain(|res| {
        let has = |name: &str| tools.iter().any(|t| t.name == name);
        match res.uri.rsplit('/').next().unwrap_or_default() {
            "audio" => has(TOOL_MUSIC_CONTROL) || has(TOOL_TTS_CONTROL),
            "desktop" => has(TOOL_OBSERVE),
            "windows" => has(gh_protocol::TOOL_WINDOWS),
            "clipboard" => has(TOOL_CLIPBOARD),
            "processes" => has(TOOL_PROCESSES),
            "status" => true,
            _ => false,
        }
    });
    let report = CapsReportPayload {
        capabilities,
        tools,
        flows_cached: vec![],
        resources,
    };
    // hello.caps_hash 与 caps.report.hash 共用协议标识。交互启动的桌面端
    // 没有服务管理器，不能声明仅托管安装支持的升级和卸载能力。
    let hash = if interactive && matches!(platform, Platform::Windows | Platform::Linux) {
        gh_protocol::task_capabilities_hash(platform)
    } else {
        crate::platform::platform_caps_hash(platform).to_owned()
    };
    CapabilitiesReport { hash, report }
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
    browser_uploader: Option<&BrowserScreenshotUploader>,
) -> MCPResult {
    if let Err(e) = validate_mcp_call(&audio.platform, call) {
        return e;
    }
    if !caps.report.tools.iter().any(|t| t.name == call.tool_name) {
        return failed(call, "E_CAP_UNSUPPORTED");
    }
    let Ok(Value::Object(args)) = serde_json::from_str::<Value>(call.arguments.get()) else {
        return failed(call, "E_TOOL_ARGUMENTS");
    };

    let local_playback = cfg!(windows) && audio.platform == Platform::Windows && !config.service_mode;

    // Go `browserNeedsApproval`：仅 `browser.eval` 与 cookie 读写（含 steps 内）需要独立审批，
    // 其余浏览器动作交由 Helper 按页面上下文执行，不在 Core 侧额外拦截。
    let browser_needs_approval = match call.tool_name.as_str() {
        gh_protocol::TOOL_BROWSER_EVAL => true,
        TOOL_BROWSER_ACT => {
            let cookie_action = |value: &Value| {
                value
                    .get("action")
                    .and_then(Value::as_str)
                    .is_some_and(|action| action == "cookie_get" || action == "cookie_set")
            };
            cookie_action(&Value::Object(args.clone()))
                || args
                    .get("steps")
                    .and_then(Value::as_array)
                    .is_some_and(|steps| steps.iter().any(cookie_action))
        }
        _ => false,
    };
    if browser_needs_approval && !call.approved {
        return failed(call, "E_CONFIRM_REQUIRED");
    }
    // Go Android：fs/shell/script/process 工具由 Core（含 Root shell）直接执行，不经 APK mcp.call。
    let android_core_tool = audio.platform == Platform::Android
        && matches!(
            call.tool_name.as_str(),
            TOOL_FS_LIST
                | TOOL_FS_READ
                | TOOL_FS_WRITE
                | TOOL_FS_MANAGE
                | TOOL_SHELL_EXEC
                | TOOL_SCRIPT_RUN
                | TOOL_PROCESSES
                | TOOL_PROCESS_MANAGE
        );
    if android_core_tool {
        let value = match call.tool_name.as_str() {
            TOOL_FS_LIST => super::tool_exec::exec_fs_list(&args),
            TOOL_FS_READ => super::tool_exec::exec_fs_read(&args),
            TOOL_FS_WRITE => super::tool_exec::exec_fs_write(&args),
            TOOL_FS_MANAGE => super::tool_exec::exec_fs_manage(&args),
            TOOL_PROCESSES => super::tool_exec::exec_process_list(&args).await,
            TOOL_PROCESS_MANAGE => super::tool_exec::exec_process_manage(&args).await,
            TOOL_SHELL_EXEC => super::tool_exec::exec_shell(&args).await,
            TOOL_SCRIPT_RUN => super::tool_exec::exec_script(&args).await,
            _ => Err("E_CAP_UNSUPPORTED".into()),
        };
        let reply = match value {
            Ok(data) => {
                let mut ok = failed(call, "");
                ok.data = to_raw_value(&data).ok();
                ok
            }
            Err(err) => failed(call, &err),
        };
        return reply;
    }
    let data = match call.tool_name.as_str() {
        TOOL_STATUS => {
            let mut res = build_status_result(call, &audio.platform, CORE_VERSION, tasks);
            if matches!(audio.platform, Platform::Android | Platform::Windows)
                && native.supports_tool(TOOL_STATUS)
            {
                let payload = json!({"call_id": call.call_id, "task_id": call.task_id, "tool_name": TOOL_STATUS, "arguments": Value::Object(args.clone()), "approved": call.approved});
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
                            permissions.insert("desktop_helper".into(), json!(snap.helper_state == "ready"));
                            permissions.insert("audio_ready".into(), json!(snap.audio_ready));
                            permissions.insert("mcp_ready".into(), json!(snap.mcp_ready));
                            permissions.insert("helper_version".into(), json!(snap.version));
                            if audio.platform == Platform::Android {
                                permissions.insert("accessibility_ready".into(), json!(snap.accessibility_ready));
                            }
                            permissions.insert(
                                "browser_bridge_ready".into(),
                                json!(snap.browser_bridge_ready),
                            );
                        }
                    }
                    if let Some(device) = val.get_mut("device").and_then(Value::as_object_mut) {
                        if args.get("include_disks") == Some(&Value::Bool(false)) { device.remove("disks"); }
                        if args.get("include_network") == Some(&Value::Bool(false)) { device.remove("network"); }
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
            match audio.execute_speech(config, native, local_playback, &call.tool_name, &Value::Object(args.clone())).await {
                Ok(data) => data,
                Err(err) => return failed(call, &err),
            }
        }
        TOOL_MUSIC_CONTROL | TOOL_MUSIC_SEARCH | TOOL_MUSIC_PLAY | TOOL_MUSIC_DOWNLOAD => {
            // 全部入口统一进入 Core 音频运行时：搜索/解析/下载在 Core，播放/控制按平台
            // 路由至本地 WinRT 或 Helper `audio.*` RPC（对齐 Go D025）。
            // 使用稳定作用域 `"mcp"`，避免跨轮对话（不同 task_id）导致上一轮搜索缓存的 `track_id` 失效。
            let value = audio
                .handle_with_scoped_progress(&json!({
                    "request_id": call.call_id,
                    "scope_id": "mcp",
                    "action": call.tool_name,
                    "args": Value::Object(args.clone())
                }), native, local_playback)
                .await;
            if value["ok"] != true {
                return failed(call, value["error_code"].as_str().unwrap_or("E_INTERNAL"));
            }
            value["result"].clone()
        }
        name if matches!(
            name,
            TOOL_FS_LIST
                | TOOL_FS_READ
                | TOOL_FS_WRITE
                | TOOL_FS_MANAGE
                | TOOL_PROCESSES
                | TOOL_PROCESS_MANAGE
                | TOOL_SHELL_EXEC
                | TOOL_SCRIPT_RUN
        ) || is_native_delegated_tool(name) =>
        {
            let value = match execute_core_or_native_tool(call, &args, native).await {
                Ok(v) => v,
                Err(e) => return failed(call, &e),
            };
            // Go `executeBrowserTool`：browser.act 截图动作的结果必须经控制端票据上传，
            // 回填 attachment_id 与 {tab_id,url,title}，绝不把 base64 图像直接塞进工具结果。
            if call.tool_name == TOOL_OBSERVE
                || (call.tool_name == TOOL_BROWSER_ACT
                    && browser_screenshot_action(&Value::Object(args.clone())))
            {
                let Some(uploader) = browser_uploader else {
                    return failed(call, "E_UPLOAD");
                };
                return uploader.upload(call, value).await;
            }
            value
        }
        _ => return failed(call, "E_CAP_UNSUPPORTED"),
    };

    let mut reply = failed(call, "");
    reply.data = to_raw_value(&data).ok();
    reply
}
