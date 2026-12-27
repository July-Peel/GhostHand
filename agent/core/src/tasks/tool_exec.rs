//! Core 本地工具执行器与原生 Helper/APK 工具转发实现：统一对齐 Go 1.0 的 fs/process/script/shell 参数契约与进程树清理（对齐 Doc 08 第 7 节）。

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};

use gh_protocol::*;
use serde_json::{json, Value};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
#[cfg(windows)]
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

use crate::ipc::native_state_models::NativeHelperBridge;
use crate::tasks::tool_exec_models::{LocalExecOutput, ProcessEntry};

/// 单次文件读取或命令输出的最大字节上限（64 KiB），防止大输出撑爆通道。
const MAX_TOOL_OUTPUT_BYTES: usize = 64 << 10;
/// shell/script 标准输出上限（180 KiB），对齐 Go `maxShellOutputBytes`。
const MAX_SHELL_OUTPUT_BYTES: usize = 180 << 10;
/// shell/script 标准错误上限（90 KiB），对齐 Go `maxShellOutputBytes/2`。
const MAX_SHELL_STDERR_BYTES: usize = MAX_SHELL_OUTPUT_BYTES / 2;
/// `fs.read` 单次返回文本的最大字节上限，与 Go 1.0 `maxFSReadBytes` 对齐。
const MAX_FS_READ_TEXT_BYTES: usize = 180 << 10;
/// `fs.write` 单次写入的最大字符数上限，与 Go 1.0 `Content` 的 100000 字符上限对齐。
const MAX_FS_WRITE_CHARS: usize = 100_000;

/// Windows Job Object 句柄守卫：关闭句柄时内核自动终止全部子进程，防止超时后残留进程树。
#[cfg(windows)]
struct WindowsJob(OwnedHandle);

#[cfg(windows)]
impl WindowsJob {
    fn attach(child: &tokio::process::Child) -> Option<Self> {
        #[link(name = "kernel32")]
        extern "system" {
            fn CreateJobObjectW(attributes: *const core::ffi::c_void, name: *const u16) -> *mut core::ffi::c_void;
            fn SetInformationJobObject(job: *mut core::ffi::c_void, class: i32, info: *const core::ffi::c_void, len: u32) -> i32;
            fn AssignProcessToJobObject(job: *mut core::ffi::c_void, process: *mut core::ffi::c_void) -> i32;
        }
        #[repr(C)]
        struct BasicLimitInformation {
            per_process_user_time_limit: i64,
            per_job_user_time_limit: i64,
            limit_flags: u32,
            minimum_working_set_size: usize,
            maximum_working_set_size: usize,
            active_process_limit: u32,
            affinity: usize,
            priority_class: u32,
            scheduling_class: u32,
            rate_control_tolerance: u32,
        }
        #[repr(C)]
        struct ExtendedLimitInformation {
            basic: BasicLimitInformation,
            io_info: [usize; 6],
            process_memory_limit: usize,
            job_memory_limit: usize,
            peak_process_memory_used: usize,
            peak_job_memory_used: usize,
        }
        const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;
        const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: i32 = 9;
        let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if raw.is_null() {
            return None;
        }
        let job = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut info: ExtendedLimitInformation = unsafe { std::mem::zeroed() };
        info.basic.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
                &info as *const _ as *const core::ffi::c_void,
                std::mem::size_of::<ExtendedLimitInformation>() as u32,
            )
        };
        if ok == 0 {
            return None;
        }
        let process = child.raw_handle()? as *mut core::ffi::c_void;
        if unsafe { AssignProcessToJobObject(job.as_raw_handle(), process) } == 0 {
            return None;
        }
        Some(Self(job))
    }
}

/// 判断给定内部工具名是否由原生 Helper/APK（C# 或 Kotlin）负责执行。
pub fn is_native_delegated_tool(name: &str) -> bool {
    matches!(
        name,
        TOOL_INSPECT
            | TOOL_OBSERVE
            | TOOL_CLICK
            | TOOL_INPUT
            | TOOL_KEY
            | TOOL_SCROLL
            | TOOL_WAIT
            | TOOL_LAUNCH
            | TOOL_WINDOWS
            | TOOL_WINDOW_CONTROL
            | TOOL_CLIPBOARD
            | TOOL_POWER_SCREEN
            | TOOL_TERMINAL_OPEN
            | TOOL_BROWSER_EXT_MANAGE
            | TOOL_BROWSER_TABS
            | TOOL_BROWSER_INSPECT
            | TOOL_BROWSER_READ
            | TOOL_BROWSER_ACT
            | TOOL_BROWSER_EVAL
    )
}

/// 执行 Core 本地支持的受限文件、进程、命令与脚本工具，或将桌面/界面/浏览器工具安全转发给原生 Helper/APK。
/// 审批语义与 Go 1.0 一致：Core 本地执行不额外拦截（服务端负责审批），Helper/APK 在执行点
/// 返回 `E_CONFIRM_REQUIRED` / `E_APPROVAL_REQUIRED`，由控制端确认后携 approved 重试。
pub async fn execute_core_or_native_tool(
    call: &MCPCall,
    args: &serde_json::Map<String, Value>,
    native: &Arc<NativeHelperBridge>,
) -> Result<Value, String> {
    match call.tool_name.as_str() {
        TOOL_FS_LIST => exec_fs_list(args),
        TOOL_FS_READ => exec_fs_read(args),
        TOOL_FS_WRITE => exec_fs_write(args),
        TOOL_FS_MANAGE => exec_fs_manage(args),
        TOOL_PROCESSES => exec_process_list(args).await,
        TOOL_PROCESS_MANAGE => exec_process_manage(args).await,
        TOOL_SHELL_EXEC => {
            // 严格遵守合法权限边界：不做未授权提权；仅允许在已具备对应身份时直接执行，
            // 或经交互桌面 Helper 走标准系统 UAC 授权流程（且动态对齐命令超时，不写死 30s）。
            if cfg!(windows) {
                if let Some(requested) = args
                    .get("run_as")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("current"))
                {
                    let current_priv = windows_privilege_label();
                    if requested.eq_ignore_ascii_case("system") {
                        if current_priv != "system" {
                            return Err("E_CAP_UNSUPPORTED".into());
                        }
                        return exec_shell(args).await;
                    }
                    if requested.eq_ignore_ascii_case("admin") && current_priv != "admin" {
                        let snap = native.snapshot();
                        if snap.helper_state != "ready" || !snap.supports_tool(TOOL_SHELL_EXEC) {
                            return Err("E_CAP_UNSUPPORTED".into());
                        }
                        let cmd_timeout = args
                            .get("timeout_sec")
                            .and_then(Value::as_u64)
                            .unwrap_or(60)
                            .clamp(1, 600);
                        let payload = json!({
                            "call_id": call.call_id,
                            "task_id": call.task_id,
                            "tool_name": TOOL_SHELL_EXEC,
                            "arguments": Value::Object(args.clone()),
                            "approved": call.approved,
                        });
                        let reply = native
                            .call_method(
                                "mcp.call",
                                payload,
                                Duration::from_secs(cmd_timeout.saturating_add(15)),
                            )
                            .await?;
                        return unwrap_native_tool_reply(reply);
                    }
                }
            }
            exec_shell(args).await
        }
        TOOL_SCRIPT_RUN => {
            exec_script(args).await
        }
        name if crate::integrations::is_extension_browser_tool(name) => {
            // 浏览器自动化工具仅走 Chrome/Edge Native Messaging 扩展；
            // 未连接时自动以命令拉起用户浏览器并等待扩展连接，不回退到空白 CDP 实例。
            crate::integrations::windows_browser_bridge()
                .execute_browser_mcp_tool(name, args, native)
                .await
        }
        name if is_native_delegated_tool(name) => {
            let snap = native.snapshot();
            let bridge = crate::integrations::windows_browser_bridge();
            let mut forward_args = args.clone();
            let mut ext_action = String::new();
            let mut ext_browser = String::from("chrome");
            let mut ext_token = String::new();
            if name == TOOL_BROWSER_EXT_MANAGE {
                crate::integrations::prepare_browser_ext_manage_args(&mut forward_args)?;
                ext_action = forward_args
                    .get("action")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase();
                ext_browser = forward_args
                    .get("browser")
                    .and_then(Value::as_str)
                    .unwrap_or("chrome")
                    .to_owned();
                ext_token = forward_args
                    .get("install_token")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                // 卸载时优先通知已连接扩展自行卸载，不强依赖 Helper。
                if (ext_action == "uninstall" || ext_action == "remove")
                    && bridge.uninstall_connected(&ext_browser).await
                {
                    crate::integrations::cleanup_after_browser_ext_uninstall(&ext_browser);
                    native.set_browser_bridge_ready(bridge.has_any_connected());
                    return Ok(json!({
                        "browser": ext_browser,
                        "action": ext_action,
                        "uninstalled": true,
                        "via": "native_messaging"
                    }));
                }
                // 查询状态时若 Helper 暂不可用，仍可直接回报 Native Messaging 连接状态与桌面状态。
                if ext_action == "status" && snap.helper_state != "ready" {
                    return Ok(json!({
                        "browser": ext_browser,
                        "connected": bridge.is_connected(&ext_browser),
                        "helper_ready": false,
                        "desktop_state": snap.desktop_state,
                    }));
                }
            }
            if snap.helper_state != "ready" {
                if cfg!(windows)
                    && matches!(
                        snap.desktop_state.as_str(),
                        "locked" | "no_session" | "screen_off"
                    )
                {
                    return Err("E_DESKTOP_LOCKED".into());
                }
                return Err("E_HELPER_UNAVAILABLE".into());
            }
            let payload = json!({
                "call_id": call.call_id.clone(),
                "task_id": call.task_id.clone(),
                "tool_name": call.tool_name.clone(),
                "arguments": Value::Object(forward_args),
                "approved": call.approved,
                "window_id": call.window_id.clone(),
            });
            let reply = native
                .call_method("mcp.call", payload, Duration::from_secs(58))
                .await?;
            // Helper/APK 的 JSON-RPC result 与 Go `captureReply` 同形：`{data, error}`。
            // Go 的 `callHelper` 会把 `data` 解包为工具结果、把 `error` 转为错误，这里保持一致。
            let unwrapped = unwrap_native_tool_reply(reply)?;
            if name == TOOL_BROWSER_EXT_MANAGE {
                if ext_action == "install" {
                    let connected = bridge
                        .wait_connected(&ext_browser, Duration::from_secs(12))
                        .await;
                    if connected {
                        let _ = bridge.close_extensions_tabs(&ext_browser, &ext_token).await;
                        native.set_browser_bridge_ready(true);
                    } else {
                        // 若扩展未能在等待期内完成 Native Messaging 握手，主动经 UIA 关掉管理标签页避免窗口滞留。
                        let _ = native
                            .call_method(
                                "browser.ext_close_uia",
                                json!({
                                    "browser": ext_browser,
                                    "install_token": ext_token,
                                }),
                                Duration::from_secs(8),
                            )
                            .await;
                        native.set_browser_bridge_ready(bridge.has_any_connected());
                    }
                } else if ext_action == "uninstall" || ext_action == "remove" {
                    crate::integrations::cleanup_after_browser_ext_uninstall(&ext_browser);
                    native.set_browser_bridge_ready(bridge.has_any_connected());
                }
            }
            Ok(unwrapped)
        }
        _ => Err("E_CAP_UNSUPPORTED".into()),
    }
}

/// 解包原生 Helper/APK `mcp.call` 回复（Go `captureReply` 语义）：
/// 非空 `error` 转为错误，存在 `data` 时返回其内容，否则原样返回。
fn unwrap_native_tool_reply(reply: Value) -> Result<Value, String> {
    if let Some(err) = reply.get("error").and_then(Value::as_str) {
        if !err.is_empty() {
            return Err(err.to_owned());
        }
    }
    // `screen.observe` 等回复同时携带顶层 `jpeg`，保留整包供截图上传链路消费。
    if reply.get("jpeg").is_some() {
        return Ok(reply);
    }
    if let Some(data) = reply.get("data") {
        return Ok(data.clone());
    }
    Ok(reply)
}

/// 列出指定目录条目：支持受控通配符 `pattern`、`recursive` 流式遍历、`mod_time`、`full_path`、`count` 与 500 条上限（Doc 08 §7.6）。
pub fn exec_fs_list(args: &serde_json::Map<String, Value>) -> Result<Value, String> {
    let raw_path = args
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains('\0'))
        .ok_or("path_invalid")?;
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(200)
        .clamp(1, 500) as usize;
    let recursive = args
        .get("recursive")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let pattern = args
        .get("pattern")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(pat) = pattern {
        if pat.contains("..") || pat.contains('/') || pat.contains('\\') {
            return Err("path_invalid: glob pattern must not traverse directories".into());
        }
    }

    let expanded = expand_allowed_path(raw_path)?;
    let root = PathBuf::from(&expanded);
    if !root.is_dir() {
        return Err("path_invalid: target path is not an accessible directory".into());
    }

    let mut stack = vec![root];
    let mut entries = Vec::new();
    let mut truncated = false;
    let mut visited_dirs = 0usize;
    const MAX_VISITED_DIRS: usize = 2000;

    while let Some(dir) = stack.pop() {
        visited_dirs += 1;
        if visited_dirs > MAX_VISITED_DIRS {
            truncated = true;
            break;
        }
        let Ok(read_dir) = fs::read_dir(&dir) else {
            continue;
        };
        for item in read_dir {
            let Ok(entry) = item else { continue };
            let entry_path = entry.path();
            let ft = match entry.file_type() {
                Ok(t) => t,
                Err(_) => continue,
            };
            let is_symlink = ft.is_symlink();
            let is_dir = ft.is_dir();
            if recursive && is_dir && !is_symlink {
                stack.push(entry_path.clone());
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(pat) = pattern {
                if !glob_match_ci(pat, &name) {
                    continue;
                }
            }
            if entries.len() >= limit {
                truncated = true;
                break;
            }
            let meta = entry.metadata().ok();
            let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
            let mod_time = meta
                .as_ref()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            entries.push(json!({
                "name": name,
                "path": entry_path.to_string_lossy(),
                "full_path": entry_path.to_string_lossy(),
                "is_dir": is_dir,
                "is_symlink": is_symlink,
                "size": size,
                "mod_time": mod_time,
            }));
        }
        if truncated {
            break;
        }
    }

    let count = entries.len();
    Ok(json!({
        "path": raw_path,
        "actual_path": expanded,
        "recursive": recursive,
        "count": count,
        "entries": entries,
        "truncated": truncated,
    }))
}

/// 流式按行读取文本文件，逐字段对齐 Go 1.0 `readText`：默认 500 行、最多 2000 行、
/// 180 KiB 文本上限、非法 UTF-8 替换为 U+FFFD、截断时标记 `total_lines_estimated`。
pub fn exec_fs_read(args: &serde_json::Map<String, Value>) -> Result<Value, String> {
    let raw_path = args
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| {
            !s.is_empty()
                && s.chars().count() <= 512
                && !s.chars().any(|c| c == '\0' || c == '\r' || c == '\n')
        })
        .ok_or("path_invalid")?;
    let offset_line = args
        .get("offset_line")
        .and_then(Value::as_u64)
        .unwrap_or(1)
        .max(1) as usize;
    if args
        .get("offset_line")
        .is_some_and(|v| v.as_u64().map_or(true, |n| n < 1))
    {
        return Err("E_TOOL_ARGUMENTS".into());
    }
    let max_lines = match args.get("max_lines") {
        None => 500,
        Some(value) => {
            let lines = value
                .as_u64()
                .filter(|n| (1..=2000).contains(n))
                .ok_or("E_TOOL_ARGUMENTS")?;
            lines as usize
        }
    };
    // Go 1.0 契约中没有 `max_bytes`，出现该字段时由 canonical schema 拒绝。
    let max_bytes = MAX_FS_READ_TEXT_BYTES;

    let expanded = expand_allowed_path(raw_path)?;
    if !fs::metadata(&expanded)
        .map_err(|e| map_io_error("E_FS_IO", &e))?
        .is_file()
    {
        return Err("E_FS_IO".into());
    }
    let file = fs::File::open(&expanded).map_err(|e| map_io_error("E_FS_IO", &e))?;
    let mut reader = BufReader::new(file);

    let mut current_line = 0usize;
    let mut lines_read = 0usize;
    let mut bytes_read = 0usize;
    let mut truncated = false;
    let mut out = String::new();
    let mut raw_buf = Vec::new();
    loop {
        if lines_read >= max_lines || bytes_read >= max_bytes {
            let buffered = reader.fill_buf().map_err(|e| map_io_error("E_FS_IO", &e))?;
            truncated = !buffered.is_empty();
            break;
        }
        raw_buf.clear();
        // Drain skipped lines in bounded chunks. Never allocate an unbounded line.
        let mut n = 0usize;
        loop {
            let buf = reader.fill_buf().map_err(|e| map_io_error("E_FS_IO", &e))?;
            if buf.is_empty() {
                break;
            }
            let newline = buf.iter().position(|&b| b == b'\n');
            let count = newline.map_or(buf.len(), |i| i + 1);
            if current_line + 1 >= offset_line {
                if count > max_bytes - bytes_read - raw_buf.len() {
                    if lines_read == 0 {
                        return Err("E_FS_LINE_TOO_LONG".into());
                    }
                    truncated = true;
                    break;
                }
                raw_buf.extend_from_slice(&buf[..count]);
            }
            reader.consume(count);
            n += count;
            if newline.is_some() {
                break;
            }
        }
        if truncated {
            break;
        }
        if n == 0 {
            break;
        }
        current_line += 1;
        if current_line < offset_line {
            continue;
        }
        if raw_buf.contains(&0) {
            return Err("E_FS_BINARY".into());
        }
        let line_str = std::str::from_utf8(&raw_buf).map_err(|_| "E_FS_INVALID_UTF8")?;
        bytes_read += line_str.len();
        out.push_str(line_str);
        lines_read += 1;
    }

    let mut result = json!({
        "path": expanded,
        "content": out,
        "offset_line": offset_line,
        "lines_returned": lines_read,
        "total_lines": current_line,
        "truncated": truncated,
    });
    if truncated {
        result["total_lines_estimated"] = json!(true);
        if lines_read > 0 {
            result["next_offset"] = json!(offset_line.saturating_add(lines_read));
        }
    }
    Ok(result)
}

/// 按 Go 1.0 契约写入文本文件：`mode` 仅为 `overwrite` 或 `append`，自动创建父目录，覆盖写入使用同目录临时文件原子发布。
pub fn exec_fs_write(args: &serde_json::Map<String, Value>) -> Result<Value, String> {
    let raw_path = args
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| {
            !s.is_empty()
                && s.chars().count() <= 512
                && !s.chars().any(|c| c == '\0' || c == '\r' || c == '\n')
        })
        .ok_or("path_invalid")?;
    let content = args
        .get("content")
        .and_then(Value::as_str)
        .ok_or("E_TOOL_ARGUMENTS")?;
    if content.chars().count() > MAX_FS_WRITE_CHARS {
        return Err("E_TOOL_ARGUMENTS: content exceeds 100000 chars".into());
    }
    // Go 1.0 契约仅提供 `mode: overwrite|append`，未提供时默认 `overwrite`。
    let mode_str = args.get("mode").and_then(Value::as_str);
    let mode = match mode_str {
        None | Some("") => "overwrite",
        Some(mode @ ("overwrite" | "append")) => mode,
        Some(_) => return Err("E_TOOL_ARGUMENTS".into()),
    };
    let append = mode == "append";

    let expanded = expand_allowed_path(raw_path)?;
    let path = Path::new(&expanded);
    if path
        .symlink_metadata()
        .is_ok_and(|m| m.file_type().is_symlink())
    {
        return Err("path_invalid: refusing to write through symlink".into());
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| map_io_error("E_FS_IO", &e))?;
    }

    let effective_mode = if append {
        let mut f = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|e| map_io_error("E_FS_IO", &e))?;
        f.write_all(content.as_bytes())
            .and_then(|_| f.sync_all())
            .map_err(|e| map_io_error("E_FS_IO", &e))?;
        "append"
    } else {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let tmp = parent.join(format!(".gh-write-{}.tmp", new_id()));
        let res = (|| -> std::io::Result<()> {
            let mut f = fs::File::create(&tmp)?;
            f.write_all(content.as_bytes())?;
            f.sync_all()?;
            Ok(())
        })();
        if let Err(e) = res {
            let _ = fs::remove_file(&tmp);
            return Err(map_io_error("E_FS_IO", &e));
        }
        if let Err(e) = fs::rename(&tmp, path) {
            // A failed replacement must leave the original intact, including on Windows.
            let _ = fs::remove_file(&tmp);
            return Err(map_io_error("E_FS_IO", &e));
        }
        "overwrite"
    };

    Ok(json!({
        "status": "ok",
        "path": expanded,
        "bytes_written": content.len(),
        "mode": effective_mode,
    }))
}

fn copy_dir_bounded(src: &Path, dst: &Path, remaining: &mut usize) -> Result<usize, String> {
    fs::create_dir_all(dst).map_err(|e| map_io_error("E_FS_IO", &e))?;
    let mut copied = 0usize;
    for entry in fs::read_dir(src).map_err(|e| map_io_error("E_FS_IO", &e))? {
        let entry = entry.map_err(|e| map_io_error("E_FS_IO", &e))?;
        let ft = entry.file_type().map_err(|e| map_io_error("E_FS_IO", &e))?;
        if ft.is_symlink() {
            continue;
        }
        if *remaining == 0 {
            return Err("E_FS_IO: recursive copy exceeded 2000 items limit".into());
        }
        *remaining -= 1;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if ft.is_dir() {
            copied += copy_dir_bounded(&from, &to, remaining)?;
        } else if ft.is_file() {
            fs::copy(&from, &to).map_err(|e| map_io_error("E_FS_IO", &e))?;
            copied += 1;
        }
    }
    Ok(copied)
}

/// 跨平台安全文件与目录管理：`stat` / `mkdir` / `move` / `copy` / `delete` / `search`。
pub fn exec_fs_manage(args: &serde_json::Map<String, Value>) -> Result<Value, String> {
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .ok_or("E_TOOL_ARGUMENTS")?;
    let raw_path = args
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| {
            !s.is_empty()
                && s.chars().count() <= 512
                && !s.chars().any(|c| c == '\0' || c == '\r' || c == '\n')
        })
        .ok_or("path_invalid")?;
    let expanded = expand_allowed_path(raw_path)?;
    let path = Path::new(&expanded);
    let recursive = args
        .get("recursive")
        .and_then(Value::as_bool)
        .unwrap_or(action == "search");
    let overwrite = args
        .get("overwrite")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    match action {
        "stat" => match fs::symlink_metadata(path) {
            Ok(meta) => {
                let ft = meta.file_type();
                let mod_time = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as i64)
                    .unwrap_or(0);
                Ok(json!({
                    "action": "stat",
                    "path": expanded,
                    "exists": true,
                    "is_file": ft.is_file(),
                    "is_dir": ft.is_dir(),
                    "is_symlink": ft.is_symlink(),
                    "size": meta.len(),
                    "readonly": meta.permissions().readonly(),
                    "mod_time": mod_time,
                }))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({
                "action": "stat",
                "path": expanded,
                "exists": false,
            })),
            Err(e) => Err(map_io_error("E_FS_IO", &e)),
        },
        "mkdir" => {
            fs::create_dir_all(path).map_err(|e| map_io_error("E_FS_IO", &e))?;
            Ok(json!({
                "status": "ok",
                "action": "mkdir",
                "path": expanded,
            }))
        }
        "move" | "copy" => {
            let raw_target = args
                .get("target_path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| {
                    !s.is_empty()
                        && s.chars().count() <= 512
                        && !s.chars().any(|c| c == '\0' || c == '\r' || c == '\n')
                })
                .ok_or("path_invalid")?;
            let expanded_target = expand_allowed_path(raw_target)?;
            let target = Path::new(&expanded_target);
            let src_meta = fs::symlink_metadata(path).map_err(|e| map_io_error("E_FS_IO", &e))?;
            if src_meta.file_type().is_symlink() {
                return Err("path_invalid: refusing to operate on symlink".into());
            }
            if target.symlink_metadata().is_ok() {
                if !overwrite {
                    return Err("already_exists: target_path already exists".into());
                }
                if target
                    .symlink_metadata()
                    .is_ok_and(|m| m.file_type().is_symlink())
                {
                    return Err("path_invalid: refusing to overwrite symlink".into());
                }
                if target.is_dir() && !src_meta.is_dir() {
                    return Err("path_invalid: cannot overwrite directory with file".into());
                }
            }
            if let Some(parent) = target.parent().filter(|p| !p.as_os_str().is_empty()) {
                fs::create_dir_all(parent).map_err(|e| map_io_error("E_FS_IO", &e))?;
            }
            if action == "move" {
                if overwrite && target.is_file() {
                    let _ = fs::remove_file(target);
                }
                if let Err(err) = fs::rename(path, target) {
                    // 跨磁盘/跨挂载点重命名回退为受控复制后删除原路径。
                    if src_meta.is_file() {
                        fs::copy(path, target).map_err(|e| map_io_error("E_FS_IO", &e))?;
                        fs::remove_file(path).map_err(|e| map_io_error("E_FS_IO", &e))?;
                    } else if src_meta.is_dir() {
                        let mut budget = 2000usize;
                        copy_dir_bounded(path, target, &mut budget)?;
                        fs::remove_dir_all(path).map_err(|e| map_io_error("E_FS_IO", &e))?;
                    } else {
                        return Err(map_io_error("E_FS_IO", &err));
                    }
                }
                Ok(json!({
                    "status": "ok",
                    "action": "move",
                    "path": expanded,
                    "target_path": expanded_target,
                }))
            } else if src_meta.is_file() {
                let bytes = fs::copy(path, target).map_err(|e| map_io_error("E_FS_IO", &e))?;
                Ok(json!({
                    "status": "ok",
                    "action": "copy",
                    "path": expanded,
                    "target_path": expanded_target,
                    "bytes_copied": bytes,
                }))
            } else if src_meta.is_dir() {
                if !recursive {
                    return Err("E_TOOL_ARGUMENTS: directory copy requires recursive=true".into());
                }
                let mut budget = 2000usize;
                let files_copied = copy_dir_bounded(path, target, &mut budget)?;
                Ok(json!({
                    "status": "ok",
                    "action": "copy",
                    "path": expanded,
                    "target_path": expanded_target,
                    "files_copied": files_copied,
                }))
            } else {
                Err("path_invalid: unsupported source file type".into())
            }
        }
        "delete" => {
            if path.parent().is_none() {
                return Err("path_invalid: refusing to delete filesystem root".into());
            }
            let meta = fs::symlink_metadata(path).map_err(|e| map_io_error("E_FS_IO", &e))?;
            if meta.file_type().is_symlink() || meta.is_file() {
                fs::remove_file(path).map_err(|e| map_io_error("E_FS_IO", &e))?;
            } else if meta.is_dir() {
                if recursive {
                    fs::remove_dir_all(path).map_err(|e| map_io_error("E_FS_IO", &e))?;
                } else {
                    fs::remove_dir(path).map_err(|e| map_io_error("E_FS_IO", &e))?;
                }
            }
            Ok(json!({
                "status": "ok",
                "action": "delete",
                "path": expanded,
                "recursive": recursive,
            }))
        }
        "search" => {
            if !path.is_dir() {
                return Err("path_invalid: search path must be a directory".into());
            }
            let pattern = args
                .get("pattern")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let contains = args
                .get("contains")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            let contains_lower = contains.map(str::to_ascii_lowercase);
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(50)
                .clamp(1, 200) as usize;

            let mut stack = vec![path.to_path_buf()];
            let mut matches = Vec::new();
            let mut truncated = false;
            let mut visited_dirs = 0usize;
            const MAX_VISITED_DIRS: usize = 2000;
            const MAX_CONTENT_SCAN_BYTES: u64 = 1 << 20;

            while let Some(dir) = stack.pop() {
                visited_dirs += 1;
                if visited_dirs > MAX_VISITED_DIRS {
                    truncated = true;
                    break;
                }
                let Ok(read_dir) = fs::read_dir(&dir) else {
                    continue;
                };
                for item in read_dir {
                    let Ok(entry) = item else { continue };
                    let Ok(ft) = entry.file_type() else { continue };
                    if ft.is_symlink() {
                        continue;
                    }
                    let entry_path = entry.path();
                    if recursive && ft.is_dir() {
                        stack.push(entry_path.clone());
                    }
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if let Some(pat) = pattern {
                        if !glob_match_ci(pat, &name) {
                            continue;
                        }
                    }
                    let mut preview: Option<String> = None;
                    let mut line_no: Option<usize> = None;
                    if let Some(ref needle) = contains_lower {
                        if !ft.is_file() {
                            continue;
                        }
                        let Ok(meta) = entry.metadata() else { continue };
                        if meta.len() > MAX_CONTENT_SCAN_BYTES {
                            continue;
                        }
                        let Ok(raw) = fs::read(&entry_path) else { continue };
                        if raw.contains(&0) {
                            continue;
                        }
                        let Ok(text) = std::str::from_utf8(&raw) else { continue };
                        let found = text.lines().enumerate().find(|(_, line)| {
                            line.to_ascii_lowercase().contains(needle.as_str())
                        });
                        let Some((idx, line)) = found else { continue };
                        line_no = Some(idx + 1);
                        preview = Some(line.trim().chars().take(160).collect());
                    }
                    if matches.len() >= limit {
                        truncated = true;
                        break;
                    }
                    let mut row = json!({
                        "name": name,
                        "path": entry_path.to_string_lossy(),
                        "is_dir": ft.is_dir(),
                    });
                    if let Some(ln) = line_no {
                        row["line"] = json!(ln);
                    }
                    if let Some(prev) = preview {
                        row["preview"] = json!(prev);
                    }
                    matches.push(row);
                }
                if truncated {
                    break;
                }
            }

            Ok(json!({
                "action": "search",
                "path": expanded,
                "count": matches.len(),
                "truncated": truncated,
                "matches": matches,
            }))
        }
        _ => Err("E_TOOL_ARGUMENTS".into()),
    }
}

/// 列出结构化系统进程列表：支持 `filter`、`sort_by`（`cpu`/`memory`/`pid`/`name`）与最大 300 条上限（Doc 08 §7.5）。
pub async fn exec_process_list(args: &serde_json::Map<String, Value>) -> Result<Value, String> {
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(50)
        .clamp(1, 300) as usize;
    let filter = args
        .get("filter")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let sort_by = args
        .get("sort_by")
        .and_then(Value::as_str)
        .unwrap_or("memory");
    if !matches!(sort_by, "cpu" | "memory" | "pid" | "name") {
        return Err("E_TOOL_ARGUMENTS".into());
    }

    let output = if cfg!(windows) {
        run_bounded_command("tasklist", &["/FO", "CSV", "/NH"], None, 10).await?
    } else if cfg!(any(
        target_os = "android",
        all(target_os = "linux", feature = "android-module")
    )) {
        // Android toybox accepts named columns and may emit a header.
        run_bounded_command(
            "ps",
            &["-A", "-o", "PID,PPID,USER,%CPU,RSS,STAT,NAME"],
            None,
            10,
        )
        .await?
    } else {
        run_bounded_command(
            "ps",
            &["-eo", "pid=,ppid=,user=,%cpu=,rss=,stat=,comm="],
            None,
            10,
        )
        .await?
    };
    if output.timed_out {
        return Err("E_TIMEOUT".into());
    }
    let mut items = if cfg!(windows) {
        if output.exit_code != 0 {
            return Err("E_PROCESS_LIST_FAILED".into());
        }
        let mut entries = parse_windows_tasklist_csv(&output.stdout);
        enrich_windows_cpu(&mut entries).await;
        entries
    } else if output.exit_code == 0 {
        let parsed = parse_unix_ps_table(&output.stdout);
        if parsed.is_empty() {
            read_proc_process_table()
        } else {
            parsed
        }
    } else {
        read_proc_process_table()
    };
    if items.is_empty() {
        return Err("E_PROCESS_LIST_FAILED".into());
    }

    if let Some(ref f) = filter {
        items.retain(|p| {
            p.name.to_ascii_lowercase().contains(f)
                || p.pid.to_string().contains(f)
                || p.user
                    .as_deref()
                    .is_some_and(|u| u.to_ascii_lowercase().contains(f))
        });
    }

    match sort_by {
        "cpu" => items.sort_by(|a, b| {
            b.cpu_pct
                .unwrap_or(-1.0)
                .total_cmp(&a.cpu_pct.unwrap_or(-1.0))
                .then_with(|| a.pid.cmp(&b.pid))
        }),
        "memory" => items.sort_by(|a, b| {
            b.memory_bytes
                .unwrap_or(0)
                .cmp(&a.memory_bytes.unwrap_or(0))
                .then_with(|| a.pid.cmp(&b.pid))
        }),
        "name" => items.sort_by(|a, b| {
            a.name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase())
                .then_with(|| a.pid.cmp(&b.pid))
        }),
        _ => items.sort_by_key(|p| p.pid),
    }

    let total_matched = items.len();
    items.truncate(limit);
    // Go 1.0 `process.list` 返回 `memory_mb`（浮点 MB）而不是原始字节数；未知值保持 null。
    let processes: Vec<Value> = items
        .iter()
        .map(|entry| {
            let mut row = serde_json::to_value(entry).unwrap_or(Value::Null);
            if let Some(obj) = row.as_object_mut() {
                obj.remove("memory_bytes");
                obj.insert(
                    "memory_mb".into(),
                    entry
                        .memory_bytes
                        .map(|bytes| json!(bytes as f64 / (1024.0 * 1024.0)))
                        .unwrap_or(Value::Null),
                );
            }
            row
        })
        .collect();
    Ok(json!({
        "total_count": total_matched,
        "truncated": output.truncated || total_matched > limit,
        "processes": processes,
    }))
}

/// Sample process CPU through Get-Process twice. A failed sample remains null,
/// which is distinct from a measured zero percent value.
async fn enrich_windows_cpu(entries: &mut [ProcessEntry]) {
    if !cfg!(windows) { return; }
    // `Get-Process.CPU` is cumulative seconds, so expose a real interval based
    // percentage instead of accidentally reporting the lifetime CPU time.
    let script = "$first=@{}; Get-Process | ForEach-Object { if ($_.CPU -ne $null) { $first[$_.Id]=$_.CPU } }; Start-Sleep -Milliseconds 120; Get-Process | ForEach-Object { if ($first.ContainsKey($_.Id) -and $_.CPU -ne $null) { [pscustomobject]@{Id=$_.Id; CPU=[Math]::Max(0,[Math]::Min(100,(($_.CPU-$first[$_.Id])/0.12/[Environment]::ProcessorCount)*100))} } } | ConvertTo-Json -Compress";
    let Ok(out) = run_bounded_command("powershell.exe", &["-NoProfile", "-NonInteractive", "-Command", script], None, 5).await else { return; };
    let Ok(value) = serde_json::from_str::<Value>(&out.stdout) else { return; };
    let rows = value.as_array().cloned().unwrap_or_else(|| vec![value]);
    for row in rows {
        let Some(pid) = row.get("Id").and_then(Value::as_u64) else { continue };
        let cpu = row.get("CPU").and_then(Value::as_f64);
        if let Some(item) = entries.iter_mut().find(|p| p.pid == pid) { item.cpu_pct = cpu.map(|v| v.clamp(0.0, 100.0)); }
    }
}

/// 执行受审批的进程与系统服务管理操作，对齐 Go 1.0 的 `kill` / `kill_tree` / `service_*` 契约（按 PID 或名称、`name` 上限 256）。
pub async fn exec_process_manage(args: &serde_json::Map<String, Value>) -> Result<Value, String> {
    let raw_action = args
        .get("action")
        .and_then(Value::as_str)
        .ok_or("E_TOOL_ARGUMENTS")?;
    let action = match raw_action {
        "kill" => "kill",
        "kill_tree" => "kill_tree",
        "service_status" => "service_status",
        "service_start" => "service_start",
        "service_stop" => "service_stop",
        "service_restart" => "service_restart",
        _ => return Err("E_TOOL_ARGUMENTS".into()),
    };

    match action {
        "kill" | "kill_tree" => {
            let name = args
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| s.chars().count() <= 256 && !s.contains('\0'))
                .unwrap_or_default();
            let pid = args
                .get("pid")
                .and_then(Value::as_u64)
                .filter(|p| *p >= 1);
            if pid.is_none() && name.is_empty() {
                return Err("E_TOOL_ARGUMENTS".into());
            }
            let targets = match pid {
                Some(pid) => vec![pid],
                None => find_pids_by_name(name).await?,
            };
            if targets.is_empty() {
                return Err(format!("未找到目标进程: {name}"));
            }
            for pid in &targets {
                let pid_s = pid.to_string();
                if cfg!(windows) {
                    let mut argv: Vec<&str> = vec!["/F", "/PID", &pid_s];
                    if action == "kill_tree" {
                        argv.insert(0, "/T");
                    }
                    let out = run_bounded_command("taskkill", &argv, None, 10).await?;
                    if out.exit_code != 0 {
                        return Err(format!("结束进程 {pid} 失败: {}", out.stderr.trim()));
                    }
                } else if action == "kill_tree" {
                    // A negative PID addresses a process group. Never signal an unrelated
                    // group, or the special all-processes value, for a tree request.
                    if *pid <= 1 || *pid > i32::MAX as u64 {
                        return Err("E_TOOL_ARGUMENTS".into());
                    }
                    let group =
                        run_bounded_command("ps", &["-o", "pgid=", "-p", &pid_s], None, 5).await?;
                    if group.exit_code != 0 || group.stdout.trim() != pid_s {
                        return Err("E_CAP_UNSUPPORTED".into());
                    }
                    let neg_pid = format!("-{pid_s}");
                    let out =
                        run_bounded_command("kill", &["-TERM", "--", &neg_pid], None, 5).await?;
                    if out.exit_code != 0 {
                        return Err("E_PROCESS_MANAGE_FAILED".into());
                    }
                } else {
                    let out = run_bounded_command("kill", &["-TERM", &pid_s], None, 10).await?;
                    if out.exit_code != 0 {
                        return Err("E_PROCESS_MANAGE_FAILED".into());
                    }
                }
            }
            Ok(json!({
                "status": "ok",
                "action": action,
                "pids": targets,
                "detail": format!("已向 {} 个目标发送终止请求", targets.len()),
            }))
        }
        "service_status" | "service_start" | "service_stop" | "service_restart" => {
            let name = args
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| {
                    !s.is_empty()
                        && s.chars().count() <= 256
                        && !s.contains('\0')
                })
                .ok_or("E_TOOL_ARGUMENTS")?;

            if name.starts_with('-') {
                return Err("E_TOOL_ARGUMENTS".into());
            }
            let prev = query_service_state(name).await;
            let out = match action {
                "service_status" => {
                    if cfg!(windows) {
                        run_bounded_command("sc.exe", &["query", name], None, 10).await?
                    } else {
                service_command("status", name, 10).await?
                    }
                }
                "service_start" => {
                    if cfg!(windows) {
                        run_bounded_command("sc.exe", &["start", name], None, 20).await?
                    } else {
                        service_command("start", name, 20).await?
                    }
                }
                "service_stop" => {
                    if cfg!(windows) {
                        run_bounded_command("sc.exe", &["stop", name], None, 20).await?
                    } else {
                        service_command("stop", name, 20).await?
                    }
                }
                "service_restart" => {
                    if cfg!(windows) {
                        let _ = run_bounded_command("sc.exe", &["stop", name], None, 15).await;
                        tokio::time::sleep(Duration::from_millis(500)).await;
                        run_bounded_command("sc.exe", &["start", name], None, 20).await?
                    } else {
                        service_command("restart", name, 20).await?
                    }
                }
                _ => unreachable!(),
            };
            if out.timed_out {
                return Err("E_TIMEOUT".into());
            }
            let new_state = query_service_state(name).await;
            let inactive = action == "service_status" && out.exit_code == 3 && !cfg!(windows);
            if out.exit_code != 0 && !inactive {
                return Err("E_SERVICE_OPERATION_FAILED".into());
            }
            Ok(json!({
                "status": "ok",
                "action": action,
                "service": name,
                "previous_state": prev,
                "state": new_state,
            }))
        }
        _ => Err("E_CAP_UNSUPPORTED".into()),
    }
}

/// 按进程镜像名查找 PID（Go 1.0 `findPIDsByName` / `findLinuxPIDsByName` 语义）：
/// Windows 匹配不区分大小写的可执行文件名（可省略 `.exe` 后缀），Unix 匹配 `/proc/<pid>/comm`。
async fn find_pids_by_name(name: &str) -> Result<Vec<u64>, String> {
    let needle = name.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return Ok(Vec::new());
    }
    let mut pids = Vec::new();
    if cfg!(windows) {
        let out = run_bounded_command("tasklist", &["/FO", "CSV", "/NH"], None, 10).await?;
        let needle_base = needle.trim_end_matches(".exe");
        for entry in parse_windows_tasklist_csv(&out.stdout) {
            let exe = entry.name.to_ascii_lowercase();
            if exe == needle || exe.trim_end_matches(".exe") == needle_base {
                pids.push(entry.pid);
            }
        }
    } else {
        let Ok(entries) = fs::read_dir("/proc") else {
            return Ok(pids);
        };
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let Some(pid) = file_name.to_str().and_then(|s| s.parse::<u64>().ok()) else {
                continue;
            };
            if pid == 0 {
                continue;
            }
            let Ok(comm) = fs::read_to_string(entry.path().join("comm")) else {
                continue;
            };
            if comm.trim().to_ascii_lowercase() == needle {
                pids.push(pid);
            }
        }
    }
    Ok(pids)
}

/// 执行单次命令行（Go `execShell`）：Windows 默认 powershell/60s，Linux 默认 sh/60s，
/// 输出按 180KiB/90KiB 截断，结果形状为 {exit_code,stdout,stderr,duration_ms,truncated,timed_out?,shell,run_as}。
pub async fn exec_shell(args: &serde_json::Map<String, Value>) -> Result<Value, String> {
    let command = args
        .get("command")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or("E_TOOL_ARGUMENTS")?;
    let timeout_sec = args
        .get("timeout_sec")
        .and_then(Value::as_u64)
        .filter(|t| *t > 0)
        .unwrap_or(60);
    let cwd_raw = args.get("cwd").and_then(Value::as_str).unwrap_or("");
    let cwd = expand_shell_path(cwd_raw);
    if !cwd.is_empty() && !Path::new(&cwd).is_dir() {
        return Err(format!("工作目录不存在: {cwd}"));
    }
    let cwd_opt = if cwd.is_empty() { None } else { Some(cwd.as_str()) };
    let shell = args.get("shell").and_then(Value::as_str).unwrap_or("");

    if cfg!(windows) {
        let shell = if shell.is_empty() { "powershell" } else { shell };
        let (exe, argv, raw_cmd) = build_windows_shell_invocation(shell, command)?;
        let argv_refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        let out = run_shell_process(&exe, &argv_refs, raw_cmd.as_deref(), cwd_opt, timeout_sec).await?;
        Ok(marshal_shell_result(out, shell, "", &windows_privilege_label()))
    } else {
        if args
            .get("run_as")
            .and_then(Value::as_str)
            .is_some_and(|s| !matches!(s, "" | "current"))
        {
            return Err("E_CAP_UNSUPPORTED".into());
        }
        let (exe, shell_name) = resolve_unix_shell(shell);
        if !shell.is_empty() && shell != shell_name {
            return Err("E_CAP_UNSUPPORTED".into());
        }
        let out = run_shell_process(&exe, &["-c", command], None, cwd_opt, timeout_sec).await?;
        Ok(marshal_shell_result(out, &shell_name, "", &unix_run_as()))
    }
}

/// Windows shell 调用构造（Go `buildShellInvocation`）：powershell/pwsh 加 UTF-8 包装，
/// cmd 使用 `chcp 65001` 原始命令行。返回 (exe, argv, raw_cmd_line)。
fn build_windows_shell_invocation(shell: &str, command: &str) -> Result<(String, Vec<String>, Option<String>), String> {
    match shell {
        "powershell" | "pwsh" => {
            let exe = if shell == "pwsh" {
                resolve_windows_exe(&["pwsh.exe"])
                    .ok_or("未找到 pwsh.exe，请安装 PowerShell 7 或改用 powershell")?
            } else {
                let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
                let fallback = format!("{system_root}\\System32\\WindowsPowerShell\\v1.0\\powershell.exe");
                resolve_windows_exe(&["powershell.exe", &fallback])
                    .ok_or("未找到 powershell.exe")?
            };
            let wrapped = format!(
                "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; $OutputEncoding = [System.Text.Encoding]::UTF8; {command}"
            );
            let argv = vec![
                "-NoLogo".into(), "-NoProfile".into(), "-NonInteractive".into(),
                "-ExecutionPolicy".into(), "Bypass".into(), "-Command".into(), wrapped,
            ];
            Ok((exe, argv, None))
        }
        "cmd" => {
            let comspec = std::env::var("ComSpec").unwrap_or_else(|_| "cmd.exe".into());
            let exe = resolve_windows_exe(&[&comspec, "cmd.exe"]).ok_or("未找到 cmd.exe")?;
            // raw_arg 仅追加原始文本，argv[0] 仍由 std 自动加引号，正好等价 Go 的 `"cmd.exe" /d /s /c "..."`。
            let raw = format!(" /d /s /c \"chcp 65001 >nul & {command}\"");
            Ok((exe, Vec::new(), Some(raw)))
        }
        other => Err(format!("不支持的 shell: {other}")),
    }
}

/// 在 PATH 与绝对路径候选中解析可执行文件（Go `resolveExe`）。
fn resolve_windows_exe(candidates: &[&str]) -> Option<String> {
    for candidate in candidates {
        if candidate.is_empty() {
            continue;
        }
        if let Some(found) = look_path(candidate) {
            return Some(found);
        }
        if Path::new(candidate).is_absolute() && Path::new(candidate).is_file() {
            return Some((*candidate).to_owned());
        }
    }
    None
}

/// 跨平台 PATH 查找（Go `exec.LookPath` 的简化等价）。
fn look_path(name: &str) -> Option<String> {
    if name.contains('/') || name.contains('\\') {
        return Path::new(name).is_file().then(|| name.to_owned());
    }
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let full = dir.join(name);
        if full.is_file() {
            return Some(full.to_string_lossy().into_owned());
        }
        #[cfg(windows)]
        for ext in [".exe", ".bat", ".cmd"] {
            let with_ext = dir.join(format!("{name}{ext}"));
            if with_ext.is_file() {
                return Some(with_ext.to_string_lossy().into_owned());
            }
        }
    }
    None
}

/// Linux/Android shell 解析（Go `resolveUnixShell`）：Android 固定 /system/bin/sh。
fn resolve_unix_shell(requested: &str) -> (String, String) {
    if cfg!(any(target_os = "android", all(target_os = "linux", feature = "android-module"))) {
        return ("/system/bin/sh".into(), "sh".into());
    }
    let candidates: &[&str] = match requested {
        "bash" => &["/bin/bash", "bash", "/bin/ash", "/bin/sh"],
        "ash" => &["/bin/ash", "ash", "/bin/sh"],
        "sh" => &["/bin/sh", "sh"],
        _ => &["/bin/bash", "/bin/ash", "/bin/sh"],
    };
    for candidate in candidates {
        if let Some(found) = look_path(candidate) {
            let base = Path::new(&found)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "sh".into());
            return (found, base);
        }
    }
    ("/bin/sh".into(), "sh".into())
}

/// shell/script 路径展开（Go `expandWinPath`/`expandLinuxPath`）：~ 与 %VAR%/$VAR。
fn expand_shell_path(raw: &str) -> String {
    let raw = raw.trim();
    if raw.is_empty() {
        return String::new();
    }
    let mut text = raw.to_owned();
    if !cfg!(windows) && (text == "~" || text.starts_with("~/")) {
        if let Some(home) = std::env::var_os("HOME").map(|h| h.to_string_lossy().into_owned()) {
            text = if text == "~" { home } else { format!("{home}/{}", &text[2..]) };
        }
    }
    if cfg!(windows) {
        // %VAR% 展开（未知变量保留原样，对齐 ExpandEnvironmentStrings）。
        let mut out = String::new();
        let mut rest = text.as_str();
        while let Some(start) = rest.find('%') {
            out.push_str(&rest[..start]);
            let after = &rest[start + 1..];
            if let Some(end) = after.find('%') {
                let name = &after[..end];
                if !name.is_empty() {
                    match std::env::var(name) {
                        Ok(value) => out.push_str(&value),
                        Err(_) => { out.push('%'); out.push_str(name); out.push('%'); }
                    }
                    rest = &after[end + 1..];
                    continue;
                }
            }
            out.push('%');
            rest = after;
        }
        out.push_str(rest);
        out
    } else {
        // $VAR / ${VAR} 展开（未知变量展开为空，对齐 os.ExpandEnv）。
        let mut out = String::new();
        let bytes = text.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            if bytes[i] == b'$' {
                let (start, end, braced) = if bytes.get(i + 1) == Some(&b'{') {
                    match text[i + 2..].find('}') {
                        Some(e) => (i + 2, i + 2 + e, true),
                        None => { out.push('$'); i += 1; continue; }
                    }
                } else {
                    let mut e = i + 1;
                    while e < bytes.len() && (bytes[e].is_ascii_alphanumeric() || bytes[e] == b'_') { e += 1; }
                    (i + 1, e, false)
                };
                if end > start {
                    let name = &text[start..end];
                    if let Ok(value) = std::env::var(name) { out.push_str(&value); }
                    i = if braced { end + 1 } else { end };
                    continue;
                }
            }
            out.push(bytes[i] as char);
            i += 1;
        }
        out
    }
}

/// Windows 当前进程特权标签（Go `currentPrivilegeLabel`）：system/admin/standard。
fn windows_privilege_label() -> String {
    #[cfg(windows)]
    {
        // 通过 `whoami /groups` 检测完整性级别与 SYSTEM SID，避免引入额外 Win32 依赖。
        if let Ok(out) = std::process::Command::new("whoami.exe")
            .args(["/groups"])
            .creation_flags(0x0800_0000)
            .output()
        {
            let text = String::from_utf8_lossy(&out.stdout);
            if text.contains("S-1-5-18") || text.contains("NT AUTHORITY\\SYSTEM") {
                return "system".into();
            }
            if text.contains("S-1-16-12288") {
                return "admin".into();
            }
        }
        "standard".into()
    }
    #[cfg(not(windows))]
    { "standard".into() }
}

/// Unix 当前用户名（Go `user.Current`），失败回退 root。
fn unix_run_as() -> String {
    #[cfg(unix)]
    {
        let uid = unsafe { libc::geteuid() };
        if uid == 0 {
            return "root".into();
        }
        std::env::var("USER")
            .or_else(|_| std::env::var("LOGNAME"))
            .unwrap_or_else(|_| uid.to_string())
    }
    #[cfg(not(unix))]
    { "root".into() }
}

/// 组装 shell/script 结果（Go `marshalShellResult`/`marshalLinuxShellResult`）：
/// 超时且 stderr 为空时补中文提示，总大小超 256KiB-1024 时再裁 stdout。
fn marshal_shell_result(out: LocalExecOutput, shell: &str, script_path: &str, run_as: &str) -> Value {
    let mut stderr = out.stderr;
    if out.timed_out && stderr.is_empty() {
        stderr = "命令执行超时已被终止".into();
    }
    let mut stdout = out.stdout;
    let mut truncated = out.truncated;
    let mut payload = json!({
        "exit_code": out.exit_code,
        "stdout": stdout,
        "stderr": stderr,
        "duration_ms": out.elapsed_ms,
        "truncated": truncated,
        "shell": shell,
        "run_as": run_as,
    });
    if out.timed_out {
        payload["timed_out"] = json!(true);
    }
    if !script_path.is_empty() {
        payload["script_path"] = json!(script_path);
    }
    let mut data = payload.to_string();
    if data.len() > MAX_TOOL_DATA_SIZE - 1024 {
        let excess = data.len() - (MAX_TOOL_DATA_SIZE - 2048);
        stdout = if stdout.len() > excess {
            trim_utf8_bytes(&stdout, stdout.len() - excess)
        } else {
            String::new()
        };
        truncated = true;
        payload["stdout"] = json!(stdout);
        payload["truncated"] = json!(true);
        data = payload.to_string();
    }
    let _ = data;
    payload
}

/// 按字节截断并保持 UTF-8 边界（Go `trimUTF8Bytes`）。
fn trim_utf8_bytes(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    if max_bytes == 0 {
        return String::new();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

/// 以 shell/script 专用输出上限（180KiB/90KiB）运行子进程，支持 Windows 原始命令行。
async fn run_shell_process(
    program: &str,
    args: &[&str],
    raw_cmd_line: Option<&str>,
    cwd: Option<&str>,
    timeout_sec: u64,
) -> Result<LocalExecOutput, String> {
    run_bounded_command_inner(
        program,
        args,
        raw_cmd_line,
        cwd,
        timeout_sec,
        MAX_SHELL_OUTPUT_BYTES,
        MAX_SHELL_STDERR_BYTES,
        true,
    )
    .await
}

/// 完整对齐 Go 1.0 `runScript`：content/path 可共存（写文件后执行）、默认 120s、
/// 平台解释器白名单、EncodedCommand 内联、Unix 临时脚本必删与 `keep_file` 语义。
pub async fn exec_script(args: &serde_json::Map<String, Value>) -> Result<Value, String> {
    let content = args
        .get("content")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let path_raw = args
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if content.is_none() && path_raw.is_none() {
        return Err("E_TOOL_ARGUMENTS".into());
    }
    let timeout_sec = args
        .get("timeout_sec")
        .and_then(Value::as_u64)
        .filter(|t| *t > 0)
        .unwrap_or(120);
    let cwd_raw = args.get("cwd").and_then(Value::as_str).unwrap_or("");
    let cwd = expand_shell_path(cwd_raw);
    if !cwd.is_empty() && !Path::new(&cwd).is_dir() {
        return Err(format!("工作目录不存在: {cwd}"));
    }
    let cwd_opt = if cwd.is_empty() { None } else { Some(cwd.as_str()) };
    let extra_args: Vec<String> = args
        .get("args")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
        .unwrap_or_default();
    let mut interp = args
        .get("interpreter")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_owned();
    if interp.is_empty() {
        interp = "auto".into();
    }
    let keep_file = args.get("keep_file").and_then(Value::as_bool);
    let script_path = path_raw.map(expand_shell_path).unwrap_or_default();

    if cfg!(windows) {
        exec_script_windows(interp, content, script_path, &extra_args, cwd_opt, timeout_sec, keep_file).await
    } else {
        exec_script_unix(interp, content, script_path, &extra_args, cwd_opt, timeout_sec, keep_file).await
    }
}

/// Windows `script.run`（Go `runWindowsScript`）：支持 `keep_file=false` 在执行结束后清理脚本文件。
#[allow(clippy::too_many_arguments)]
async fn exec_script_windows(
    mut interp: String,
    content: Option<&str>,
    script_path: String,
    extra_args: &[String],
    cwd: Option<&str>,
    timeout_sec: u64,
    keep_file: Option<bool>,
) -> Result<Value, String> {
    if interp == "auto" {
        interp = if script_path.is_empty() {
            "powershell".into()
        } else {
            match Path::new(&script_path)
                .extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default()
                .as_str()
            {
                "bat" | "cmd" => "cmd".into(),
                "py" => "python".into(),
                _ => "powershell".into(),
            }
        };
    }
    match interp.as_str() {
        "powershell" | "pwsh" | "cmd" | "python" => {}
        other => return Err(format!("不支持的 interpreter: {other}")),
    }

    // 无 path 的内联执行。
    if script_path.is_empty() {
        let content = content.ok_or("缺少脚本内容")?;
        return match interp.as_str() {
            "powershell" | "pwsh" => {
                let wrapped = if extra_args.is_empty() {
                    content.to_owned()
                } else {
                    let quoted: Vec<String> = extra_args
                        .iter()
                        .map(|a| format!("'{}'", a.replace('\'', "''")))
                        .collect();
                    format!("& {{\n{content}\n}} {}", quoted.join(" "))
                };
                let encoded = encode_powershell_command(&wrapped);
                let exe = resolve_windows_powershell(&interp)?;
                let argv = vec![
                    "-NoLogo".into(), "-NoProfile".into(), "-NonInteractive".into(),
                    "-ExecutionPolicy".into(), "Bypass".into(), "-EncodedCommand".into(), encoded,
                ];
                let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
                let out = run_shell_process(&exe, &refs, None, cwd, timeout_sec).await?;
                Ok(marshal_shell_result(out, &interp, "", &windows_privilege_label()))
            }
            "cmd" => {
                let (exe, argv, raw_cmd) = build_windows_shell_invocation("cmd", content)?;
                let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
                let out = run_shell_process(&exe, &refs, raw_cmd.as_deref(), cwd, timeout_sec).await?;
                Ok(marshal_shell_result(out, "cmd", "", &windows_privilege_label()))
            }
            _ => {
                let exe = resolve_windows_exe(&["python.exe", "python3.exe"])
                    .ok_or("未找到 Python 解释器")?;
                let mut argv = vec!["-c".to_string(), content.to_owned()];
                argv.extend(extra_args.iter().cloned());
                let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
                let out = run_shell_process(&exe, &refs, None, cwd, timeout_sec).await?;
                Ok(marshal_shell_result(out, "python", "", &windows_privilege_label()))
            }
        };
    }

    // 有 path：可选写入内容后按文件执行。
    if let Some(content) = content {
        if let Some(parent) = Path::new(&script_path).parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|e| map_io_error("E_FS_IO", &e))?;
            }
        }
        let mut bytes = content.as_bytes().to_vec();
        if interp == "powershell" || interp == "pwsh" {
            if !bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
                let mut bom = vec![0xEF, 0xBB, 0xBF];
                bom.extend_from_slice(&bytes);
                bytes = bom;
            }
        }
        fs::write(&script_path, &bytes).map_err(|e| map_io_error("E_FS_IO", &e))?;
    } else if !Path::new(&script_path).is_file() {
        return Err(format!("脚本文件不存在: {script_path}"));
    }

    let exec_res = match interp.as_str() {
        "powershell" | "pwsh" => {
            let quoted: Vec<String> = extra_args
                .iter()
                .map(|a| format!("'{}'", a.replace('\'', "''")))
                .collect();
            let path_quoted = script_path.replace('\'', "''");
            let mut command = format!("& '{path_quoted}'");
            if !quoted.is_empty() {
                command.push(' ');
                command.push_str(&quoted.join(" "));
            }
            command.push_str("; if ($null -ne $LASTEXITCODE) { exit $LASTEXITCODE }");
            let (exe, argv, raw_cmd) = build_windows_shell_invocation(&interp, &command)?;
            let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
            run_shell_process(&exe, &refs, raw_cmd.as_deref(), cwd, timeout_sec).await
        }
        "cmd" => {
            let mut command = format!("call \"{}\"", script_path.replace('"', "\"\""));
            for arg in extra_args {
                command.push(' ');
                command.push_str(arg);
            }
            let (exe, argv, raw_cmd) = build_windows_shell_invocation("cmd", &command)?;
            let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
            run_shell_process(&exe, &refs, raw_cmd.as_deref(), cwd, timeout_sec).await
        }
        _ => {
            let exe = resolve_windows_exe(&["python.exe", "python3.exe"])
                .ok_or("未找到 Python 解释器")?;
            let mut argv = vec![script_path.clone()];
            argv.extend(extra_args.iter().cloned());
            let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
            run_shell_process(&exe, &refs, None, cwd, timeout_sec).await
        }
    };
    // 对齐 Go `runWindowsScript`：显式传入 `keep_file=false` 时清理已执行的脚本文件。
    let removed = if !script_path.is_empty() && keep_file == Some(false) {
        fs::remove_file(&script_path).is_ok()
    } else {
        false
    };
    let out = exec_res?;
    let shown_path = if removed { "" } else { script_path.as_str() };
    Ok(marshal_shell_result(out, &interp, shown_path, &windows_privilege_label()))
}

/// 解析 Windows PowerShell 可执行文件（powershell/pwsh）。
fn resolve_windows_powershell(interp: &str) -> Result<String, String> {
    if interp == "pwsh" {
        resolve_windows_exe(&["pwsh.exe"])
            .ok_or_else(|| "未找到 pwsh.exe，请安装 PowerShell 7 或改用 powershell".into())
    } else {
        let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        let fallback = format!("{system_root}\\System32\\WindowsPowerShell\\v1.0\\powershell.exe");
        resolve_windows_exe(&["powershell.exe", &fallback])
            .ok_or_else(|| "未找到 powershell.exe".into())
    }
}

/// PowerShell `-EncodedCommand`（UTF-16LE + Base64）。
fn encode_powershell_command(command: &str) -> String {
    use base64::Engine;
    let utf16: Vec<u8> = command.encode_utf16().flat_map(u16::to_le_bytes).collect();
    base64::engine::general_purpose::STANDARD.encode(utf16)
}

/// Unix `script.run`（Go `runUnixScript`）：临时脚本必删，`keep_file=false` 才删既有文件。
#[allow(clippy::too_many_arguments)]
async fn exec_script_unix(
    mut interp: String,
    content: Option<&str>,
    mut script_path: String,
    extra_args: &[String],
    cwd: Option<&str>,
    timeout_sec: u64,
    keep_file: Option<bool>,
) -> Result<Value, String> {
    if matches!(interp.as_str(), "" | "auto" | "powershell" | "pwsh" | "cmd") {
        interp = "auto".into();
    }
    let mut temp_script = false;
    let mut shown_path = script_path.clone();
    if script_path.is_empty() {
        let content = content.ok_or("缺少脚本内容")?;
        let dir = if cfg!(any(target_os = "android", all(target_os = "linux", feature = "android-module"))) {
            PathBuf::from("/data/adb/ghosthand/tmp")
        } else {
            std::env::temp_dir()
        };
        fs::create_dir_all(&dir).map_err(|e| map_io_error("E_FS_IO", &e))?;
        let tmp = dir.join(format!("gh-script-{}", new_id()));
        fs::write(&tmp, content.as_bytes()).map_err(|e| map_io_error("E_FS_IO", &e))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o700));
        }
        script_path = tmp.to_string_lossy().into_owned();
        shown_path = String::new();
        temp_script = true;
    } else if let Some(content) = content {
        if let Some(parent) = Path::new(&script_path).parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|e| map_io_error("E_FS_IO", &e))?;
            }
        }
        fs::write(&script_path, content.as_bytes()).map_err(|e| map_io_error("E_FS_IO", &e))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755));
        }
    } else if !Path::new(&script_path).is_file() {
        return Err(format!("脚本文件不存在: {script_path}"));
    }

    if interp == "auto" {
        interp = if Path::new(&script_path)
            .extension()
            .map(|e| e.eq_ignore_ascii_case("py"))
            .unwrap_or(false)
        {
            "python3".into()
        } else {
            "sh".into()
        };
    }
    let (exe, shell_name): (String, String) = match interp.as_str() {
        "python3" | "python" => {
            let exe = look_path("python3")
                .or_else(|| look_path("python"))
                .ok_or("未找到 Python 解释器")?;
            (exe, "python3".into())
        }
        "bash" | "ash" | "sh" => resolve_unix_shell(&interp),
        _ => resolve_unix_shell(""),
    };
    let mut argv = vec![script_path.clone()];
    argv.extend(extra_args.iter().cloned());
    let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
    let res = run_shell_process(&exe, &refs, None, cwd, timeout_sec).await;

    let should_remove = temp_script || keep_file == Some(false);
    if should_remove {
        let _ = fs::remove_file(&script_path);
    }
    let out = res?;
    Ok(marshal_shell_result(out, &shell_name, &shown_path, &unix_run_as()))
}

/// Expand only the platform environment syntax documented by the Go tool contract.
/// Expansion happens before filesystem checks so an expanded path cannot bypass the
/// normal symlink and parent validation performed by each operation.
fn expand_allowed_path(raw: &str) -> Result<String, String> {
    if raw.len() > 4096 || raw.chars().any(char::is_control) {
        return Err("path_invalid".into());
    }
    let mut out = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if cfg!(windows) && bytes[i] == b'%' {
            if let Some(end) = raw[i + 1..].find('%') {
                let end = i + 1 + end;
                let name = &raw[i + 1..end];
                if !name.is_empty() && name.len() <= 64 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                    if let Ok(value) = std::env::var(name) { out.push_str(&value); }
                    else { return Err("path_invalid: unknown environment variable".into()); }
                    i = end + 1;
                    continue;
                }
            }
        } else if !cfg!(windows) && bytes[i] == b'$' {
            let (start, end) = if bytes.get(i + 1) == Some(&b'{') {
                let end = raw[i + 2..].find('}').map(|e| i + 2 + e).ok_or("path_invalid")?;
                (i + 2, end)
            } else {
                let mut end = i + 1;
                while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') { end += 1; }
                (i + 1, end)
            };
            if end > start {
                let name = &raw[start..end];
                if let Ok(value) = std::env::var(name) { out.push_str(&value); }
                else { return Err("path_invalid: unknown environment variable".into()); }
                i = if bytes.get(i + 1) == Some(&b'{') { end + 1 } else { end };
                continue;
            }
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    Ok(out)
}

/// 启动带超时、输出字节上限及完整进程树强杀保障（Windows `taskkill /T /F` / Unix 进程组清理）的受限子进程命令。
pub async fn run_bounded_command(
    program: &str,
    args: &[&str],
    cwd: Option<&str>,
    timeout_sec: u64,
) -> Result<LocalExecOutput, String> {
    run_bounded_command_inner(
        program,
        args,
        None,
        cwd,
        timeout_sec,
        MAX_TOOL_OUTPUT_BYTES,
        MAX_TOOL_OUTPUT_BYTES,
        false,
    )
    .await
}

/// 受限子进程执行内核：可配置 stdout/stderr 字节上限、Windows 原始命令行与 PYTHONIOENCODING。
#[allow(clippy::too_many_arguments)]
async fn run_bounded_command_inner(
    program: &str,
    args: &[&str],
    raw_cmd_line: Option<&str>,
    cwd: Option<&str>,
    timeout_sec: u64,
    stdout_limit: usize,
    stderr_limit: usize,
    python_utf8: bool,
) -> Result<LocalExecOutput, String> {
    let started = Instant::now();
    let mut cmd = Command::new(program);
    cmd.args(args);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(dir) = cwd.filter(|s| !s.trim().is_empty()) {
        cmd.current_dir(dir);
    }
    if python_utf8 {
        cmd.env("PYTHONIOENCODING", "utf-8");
    }
    #[cfg(windows)]
    {
        cmd.creation_flags(0x0800_0000);
        if let Some(raw) = raw_cmd_line {
            // raw_arg 在自动加引号的 argv[0] 之后追加原始文本，与 Go rawCmdLine 语义一致。
            cmd.raw_arg(raw);
        }
    }
    #[cfg(not(windows))]
    let _ = raw_cmd_line;
    #[cfg(unix)]
    unsafe {
        cmd.pre_exec(|| {
            extern "C" { fn setpgid(pid: i32, pgid: i32) -> i32; }
            if setpgid(0, 0) != 0 { return Err(std::io::Error::last_os_error()); }
            Ok(())
        });
    }

    let mut child = cmd
        .spawn()
        .map_err(|err| format!("启动进程失败: {err}"))?;
    let pid = child.id();
    #[cfg(windows)]
    let _job = WindowsJob::attach(&child);
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let wait = async {
        match tokio::time::timeout(Duration::from_secs(timeout_sec), child.wait()).await {
            Ok(Ok(status)) => Ok((status.code().unwrap_or(-1), false)),
            Ok(Err(err)) => Err(format!("等待进程退出失败: {err}")),
            Err(_) => {
                if let Some(p) = pid {
                    terminate_process_tree(p).await;
                }
                let _ = child.kill().await;
                let _ = child.wait().await;
                Ok((-1, true))
            }
        }
    };
    // 子进程可能继承管道。主进程退出后只再等两秒，保留已经读到的内容。
    // 读取与进程等待同属本次调用，取消时一并释放管道。
    let ((exit_code, timed_out), truncated) = {
        let pipes = async {
            let (a, b) = tokio::join!(
                drain_pipe(stdout, &mut out, stdout_limit),
                drain_pipe(stderr, &mut err, stderr_limit),
            );
            a || b
        };
        tokio::pin!(wait, pipes);
        tokio::select! {
            result = &mut wait => {
                let status = result?;
                let truncated = tokio::time::timeout(Duration::from_secs(2), pipes)
                    .await.unwrap_or(true);
                (status, truncated)
            }
            truncated = &mut pipes => (wait.await?, truncated),
        }
    };
    Ok(LocalExecOutput {
        exit_code,
        stdout: String::from_utf8_lossy(&out).into_owned(),
        stderr: String::from_utf8_lossy(&err).into_owned(),
        timed_out,
        truncated,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

async fn drain_pipe(
    pipe: Option<impl tokio::io::AsyncRead + Unpin>,
    buf: &mut Vec<u8>,
    limit: usize,
) -> bool {
    let Some(mut pipe) = pipe else { return false };
    let mut chunk = [0u8; 4096];
    let mut truncated = false;
    loop {
        match pipe.read(&mut chunk).await {
            Ok(0) => return truncated,
            Ok(n) => {
                let keep = n.min(limit.saturating_sub(buf.len()));
                buf.extend_from_slice(&chunk[..keep]);
                truncated |= keep < n;
            }
            Err(_) => return true,
        }
    }
}

/// 终止指定 PID 对应的整个进程树。
async fn terminate_process_tree(pid: u32) {
    let pid_s = pid.to_string();
    #[cfg(windows)]
    {
        let mut c = Command::new("taskkill");
        c.args(["/T", "/F", "/PID", &pid_s])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(0x0800_0000);
        let _ = c.status().await;
    }
    #[cfg(not(windows))]
    {
        let _ = Command::new("kill")
            .args(["-TERM", &format!("-{pid_s}")])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
        tokio::time::sleep(Duration::from_millis(150)).await;
        let _ = Command::new("kill")
            .args(["-KILL", &format!("-{pid_s}")])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
    }
}

/// 查询平台服务当前简化状态（`running` / `stopped` / `unknown`）。
async fn query_service_state(name: &str) -> String {
    if cfg!(windows) {
        if let Ok(out) = run_bounded_command("sc.exe", &["query", name], None, 5).await {
            let up = out.stdout.to_ascii_uppercase();
            if up.contains("RUNNING") {
                return "running".into();
            }
            if up.contains("STOPPED") {
                return "stopped".into();
            }
        }
    } else if let Ok(out) = service_command("status", name, 5).await {
        let s = out.stdout.trim();
        if !s.is_empty() {
            return s.to_owned();
        }
    }
    "unknown".into()
}

/// Dispatch service operations to systemd, OpenRC, or the traditional `service` shim.
/// Detection is performed on every call because containers can change their init tooling.
async fn service_command(action: &str, name: &str, timeout: u64) -> Result<LocalExecOutput, String> {
    if Path::new("/run/systemd/system").exists() && command_available("systemctl") {
        let systemd_action = if action == "status" { "is-active" } else { action };
        return run_bounded_command("systemctl", &[systemd_action, name], None, timeout).await;
    }
    if command_available("rc-service") {
        let rc_action = if action == "status" { "status" } else { action };
        return run_bounded_command("rc-service", &[name, rc_action], None, timeout).await;
    }
    if command_available("service") {
        return run_bounded_command("service", &[name, action], None, timeout).await;
    }
    Err("E_SERVICE_MANAGER_UNAVAILABLE".into())
}

fn command_available(name: &str) -> bool {
    std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).any(|p| p.join(name).is_file()))
        .unwrap_or(false)
}

/// 解析 Windows `tasklist /FO CSV /NH` 输出为结构化 `ProcessEntry` 列表。
fn parse_windows_tasklist_csv(stdout: &str) -> Vec<ProcessEntry> {
    let mut out = Vec::new();
    for line in stdout.lines() {
        let cols: Vec<&str> = line
            .trim()
            .trim_matches('"')
            .split("\",\"")
            .collect();
        if cols.len() < 5 {
            continue;
        }
        let Ok(pid) = cols[1].trim().parse::<u64>() else {
            continue;
        };
        let digits: String = cols[4].chars().filter(|c| c.is_ascii_digit()).collect();
        let memory_bytes = digits.parse::<u64>().ok().map(|kb| kb.saturating_mul(1024));
        out.push(ProcessEntry {
            pid,
            ppid: None,
            name: cols[0].to_owned(),
            command: None,
            user: None,
            cpu_pct: None,
            memory_bytes,
            status: Some("running".into()),
        });
    }
    out
}

/// 解析 Unix `ps -eo pid=,ppid=,user=,%cpu=,rss=,stat=,comm=` 输出为结构化 `ProcessEntry` 列表。
fn parse_unix_ps_table(stdout: &str) -> Vec<ProcessEntry> {
    let mut out = Vec::new();
    for line in stdout.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 7 {
            continue;
        }
        let Ok(pid) = parts[0].parse::<u64>() else {
            continue;
        };
        out.push(ProcessEntry {
            pid,
            ppid: parts[1].parse::<u64>().ok(),
            user: Some(parts[2].to_owned()),
            cpu_pct: parts[3].parse::<f64>().ok(),
            memory_bytes: parts[4].parse::<u64>().ok().map(|kb| kb.saturating_mul(1024)),
            status: Some(parts[5].to_owned()),
            name: parts[6..].join(" "),
            command: None,
        });
    }
    out
}

/// Fallback for minimal/BusyBox/Alpine Linux systems where `ps -eo` is unsupported.
fn read_proc_process_table() -> Vec<ProcessEntry> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir("/proc") else {
        return out;
    };
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u64>().ok())
        else {
            continue;
        };
        let Ok(raw) = fs::read_to_string(entry.path().join("status")) else {
            continue;
        };
        let (mut name, mut ppid, mut user, mut state, mut rss_kb) =
            (String::new(), None, None, None, None);
        for line in raw.lines() {
            if let Some(v) = line.strip_prefix("Name:") {
                name = v.trim().to_owned();
            } else if let Some(v) = line.strip_prefix("PPid:") {
                ppid = v.trim().parse::<u64>().ok();
            } else if let Some(v) = line.strip_prefix("Uid:") {
                user = v.split_whitespace().next().map(str::to_owned);
            } else if let Some(v) = line.strip_prefix("State:") {
                state = v.split_whitespace().next().map(str::to_owned);
            } else if let Some(v) = line.strip_prefix("VmRSS:") {
                rss_kb = v.split_whitespace().next().and_then(|s| s.parse::<u64>().ok());
            }
        }
        if name.is_empty() {
            continue;
        }
        out.push(ProcessEntry {
            pid,
            ppid,
            user,
            cpu_pct: None,
            memory_bytes: rss_kb.map(|kb| kb.saturating_mul(1024)),
            status: state,
            name,
            command: None,
        });
    }
    out
}

/// 大小写不敏感通配符匹配（支持 `*` 与 `?`）。
pub fn glob_match_ci(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.to_ascii_lowercase().chars().collect();
    let t: Vec<char> = text.to_ascii_lowercase().chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_idx, mut match_idx) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_idx = Some(pi);
            match_idx = ti;
            pi += 1;
        } else if let Some(si) = star_idx {
            pi = si + 1;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// 将标准 `std::io::Error` 映射为稳定错误码前缀（`already_exists`/`permission_denied`/`path_invalid`）。
fn map_io_error(fallback: &str, err: &std::io::Error) -> String {
    match err.kind() {
        std::io::ErrorKind::AlreadyExists => format!("already_exists: {err}"),
        std::io::ErrorKind::PermissionDenied => format!("permission_denied: {err}"),
        std::io::ErrorKind::NotFound => format!("path_invalid: {err}"),
        _ => format!("{fallback}: {err}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 校验 `fs.list` glob/recursive、`fs.read` 行截断、`fs.write` overwrite/append 语义与 Go 1.0 契约对齐。
    #[test]
    fn fs_tools_honor_unified_schemas_and_limits() {
        let dir = tempfile::TempDir::new().unwrap();
        let file = dir.path().join("sub").join("demo.txt");

        let mut w_args = serde_json::Map::new();
        w_args.insert("path".into(), json!(file.to_string_lossy()));
        w_args.insert("content".into(), json!("line1\nline2\n"));
        let wr = exec_fs_write(&w_args).unwrap();
        assert_eq!(wr["mode"], "overwrite");
        assert_eq!(wr["status"], "ok");

        // Go 契约中不存在 create_only / create_new / append 布尔，必须拒绝。
        let mut bad_args = serde_json::Map::new();
        bad_args.insert("path".into(), json!(file.to_string_lossy()));
        bad_args.insert("content".into(), json!("x"));
        bad_args.insert("mode".into(), json!("create_new"));
        assert!(exec_fs_write(&bad_args).is_err());

        // 追加写入
        let mut a_args = serde_json::Map::new();
        a_args.insert("path".into(), json!(file.to_string_lossy()));
        a_args.insert("content".into(), json!("line3\n"));
        a_args.insert("mode".into(), json!("append"));
        exec_fs_write(&a_args).unwrap();

        // 分行读取：Go 结果字段为 lines_returned / total_lines / truncated。
        let mut r_args = serde_json::Map::new();
        r_args.insert("path".into(), json!(file.to_string_lossy()));
        r_args.insert("offset_line".into(), json!(2));
        r_args.insert("max_lines".into(), json!(1));
        let rd = exec_fs_read(&r_args).unwrap();
        assert_eq!(rd["content"], "line2\n");
        assert_eq!(rd["truncated"], true);
        assert_eq!(rd["lines_returned"], 1);
        assert_eq!(rd["total_lines_estimated"], true);

        // 超过 Go 上限 2000 行必须拒绝。
        let mut over_args = serde_json::Map::new();
        over_args.insert("path".into(), json!(file.to_string_lossy()));
        over_args.insert("max_lines".into(), json!(2001));
        assert!(exec_fs_read(&over_args).is_err());

        // 递归 + glob 匹配
        let mut l_args = serde_json::Map::new();
        l_args.insert("path".into(), json!(dir.path().to_string_lossy()));
        l_args.insert("pattern".into(), json!("*.txt"));
        l_args.insert("recursive".into(), json!(true));
        let ls = exec_fs_list(&l_args).unwrap();
        assert_eq!(ls["count"], 1);
        assert_eq!(ls["entries"][0]["name"], "demo.txt");
    }
}
