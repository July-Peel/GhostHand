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
/// `fs.write` 单次写入的最大文件字节上限（2 MiB）。
const MAX_FS_WRITE_BYTES: usize = 2 << 20;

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
            | TOOL_BROWSER_ACT
            | TOOL_BROWSER_EVAL
    )
}

/// 执行 Core 本地支持的受限文件、进程、命令与脚本工具，或将桌面/界面/浏览器工具安全转发给原生 Helper/APK。
pub async fn execute_core_or_native_tool(
    call: &MCPCall,
    args: &serde_json::Map<String, Value>,
    native: &Arc<NativeHelperBridge>,
) -> Result<Value, String> {
    match call.tool_name.as_str() {
        TOOL_FS_LIST => exec_fs_list(args),
        TOOL_FS_READ => exec_fs_read(args),
        TOOL_FS_WRITE => {
            if !call.approved {
                return Err("E_APPROVAL_REQUIRED".into());
            }
            exec_fs_write(args)
        }
        TOOL_PROCESSES => exec_process_list(args).await,
        TOOL_PROCESS_MANAGE => {
            let action = args
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if action != "service_status" && !call.approved {
                return Err("E_APPROVAL_REQUIRED".into());
            }
            exec_process_manage(args).await
        }
        TOOL_SHELL_EXEC => {
            if !call.approved {
                return Err("E_APPROVAL_REQUIRED".into());
            }
            // Privileged Windows identities must cross the native service/helper
            // boundary. Running the command locally and changing the result
            // metadata would silently fabricate an elevation.
            if cfg!(windows)
                && args
                    .get("run_as")
                    .and_then(Value::as_str)
                    .is_some_and(|identity| !identity.eq_ignore_ascii_case("current"))
            {
                let snap = native.snapshot();
                if snap.helper_state != "ready" || !snap.supports_tool(TOOL_SHELL_EXEC) {
                    return Err("E_CAP_UNSUPPORTED".into());
                }
                let payload = json!({
                    "call_id": call.call_id,
                    "task_id": call.task_id,
                    "tool_name": TOOL_SHELL_EXEC,
                    "arguments": Value::Object(args.clone()),
                    "approved": call.approved,
                });
                return native
                    .call_method("mcp.call", payload, Duration::from_secs(30))
                    .await;
            }
            exec_shell(args).await
        }
        TOOL_SCRIPT_RUN => {
            if !call.approved {
                return Err("E_APPROVAL_REQUIRED".into());
            }
            exec_script(args).await
        }
        name if is_native_delegated_tool(name) => {
            let snap = native.snapshot();
            if snap.helper_state != "ready" {
                return Err("E_HELPER_UNAVAILABLE".into());
            }
            if name.starts_with("browser.")
                && name != TOOL_BROWSER_EXT_MANAGE
                && !snap.browser_bridge_ready
            {
                return Err("E_BROWSER_BRIDGE_UNAVAILABLE".into());
            }
            let payload = json!({
                "call_id": call.call_id.clone(),
                "task_id": call.task_id.clone(),
                "tool_name": call.tool_name.clone(),
                "arguments": Value::Object(args.clone()),
                "approved": call.approved,
                "window_id": call.window_id.clone(),
            });
            native
                .call_method("mcp.call", payload, Duration::from_secs(28))
                .await
        }
        _ => Err("E_CAP_UNSUPPORTED".into()),
    }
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

/// 流式按行与最大字节数读取文本文件，返回 `truncated`、`bytes_read`、`lines_read`、`next_offset`（Doc 08 §7.2）。
pub fn exec_fs_read(args: &serde_json::Map<String, Value>) -> Result<Value, String> {
    let raw_path = args
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains('\0'))
        .ok_or("path_invalid")?;
    let offset_line = args
        .get("offset_line")
        .and_then(Value::as_u64)
        .unwrap_or(1)
        .max(1) as usize;
    let max_lines = args
        .get("max_lines")
        .and_then(Value::as_u64)
        .unwrap_or(200)
        .clamp(1, 1000) as usize;
    let max_bytes = args
        .get("max_bytes")
        .and_then(Value::as_u64)
        .map(|v| (v as usize).clamp(1, MAX_TOOL_OUTPUT_BYTES))
        .unwrap_or(MAX_TOOL_OUTPUT_BYTES);

    let expanded = expand_allowed_path(raw_path)?;
    let file = fs::File::open(&expanded).map_err(|e| map_io_error("E_FS_IO", &e))?;
    let mut reader = BufReader::new(file);

    let mut current_line = 0usize;
    let mut lines_read = 0usize;
    let mut bytes_read = 0usize;
    let mut truncated = false;
    let mut is_binary = false;
    let mut out = String::new();
    let mut raw_buf = Vec::new();

    loop {
        raw_buf.clear();
        let n = reader
            .read_until(b'\n', &mut raw_buf)
            .map_err(|e| map_io_error("E_FS_IO", &e))?;
        if n == 0 {
            break;
        }
        current_line += 1;
        if current_line < offset_line {
            continue;
        }
        if lines_read >= max_lines {
            truncated = true;
            break;
        }
        if raw_buf.contains(&0) {
            is_binary = true;
            truncated = true;
            break;
        }
        let line_str = String::from_utf8_lossy(&raw_buf);
        if bytes_read + line_str.len() > max_bytes {
            let remain = max_bytes.saturating_sub(bytes_read);
            if remain > 0 {
                let slice: String = line_str
                    .chars()
                    .scan(0usize, |acc, ch| {
                        *acc += ch.len_utf8();
                        (*acc <= remain).then_some(ch)
                    })
                    .collect();
                bytes_read += slice.len();
                out.push_str(&slice);
            }
            truncated = true;
            break;
        }
        bytes_read += line_str.len();
        out.push_str(&line_str);
        lines_read += 1;
    }

    let next_offset = if truncated {
        Some(offset_line + lines_read)
    } else {
        None
    };

    Ok(json!({
        "path": raw_path,
        "actual_path": expanded,
        "offset_line": offset_line,
        "lines_read": lines_read,
        "bytes_read": bytes_read,
        "next_offset": next_offset,
        "truncated": truncated,
        "is_binary": is_binary,
        "content": out,
    }))
}

/// 统一 `append: bool`、`create_only: bool` 与向后兼容 `mode` 的原子文件写入实现（Doc 08 §7.1）。
pub fn exec_fs_write(args: &serde_json::Map<String, Value>) -> Result<Value, String> {
    let raw_path = args
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains('\0'))
        .ok_or("path_invalid")?;
    let content = args
        .get("content")
        .and_then(Value::as_str)
        .ok_or("E_TOOL_ARGUMENTS")?;
    if content.len() > MAX_FS_WRITE_BYTES {
        return Err("size_limit: content exceeds 2 MiB limit".into());
    }

    // 统一规范参数：`append: bool` 与 `create_only: bool` 优先，同时兼容旧 `mode` 字符串字段。
    let mode_str = args.get("mode").and_then(Value::as_str);
    let append = args
        .get("append")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| mode_str == Some("append"));
    let create_only = args
        .get("create_only")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| mode_str == Some("create_new"));
    if let Some(m) = mode_str {
        if !matches!(m, "overwrite" | "append" | "create_new") {
            return Err("E_TOOL_ARGUMENTS".into());
        }
    }
    if append && create_only {
        return Err("E_TOOL_ARGUMENTS: append and create_only are mutually exclusive".into());
    }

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

    let effective_mode = if create_only {
        let mut f = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(path)
            .map_err(|e| map_io_error("E_FS_IO", &e))?;
        f.write_all(content.as_bytes())
            .and_then(|_| f.sync_all())
            .map_err(|e| map_io_error("E_FS_IO", &e))?;
        "create_new"
    } else if append {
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
            // Windows 覆盖已存在目标时先回退删除再原子替换。
            let _ = fs::remove_file(path);
            if let Err(e2) = fs::rename(&tmp, path) {
                let _ = fs::remove_file(&tmp);
                return Err(map_io_error("E_FS_IO", &e2).replace("E_FS_IO", &format!("E_FS_IO ({e})")));
            }
        }
        "overwrite"
    };

    Ok(json!({
        "path": raw_path,
        "actual_path": expanded,
        "bytes_written": content.len(),
        "append": append,
        "create_only": create_only,
        "mode": effective_mode,
    }))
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

    let mut items = if cfg!(windows) {
        let output = run_bounded_command("tasklist", &["/FO", "CSV", "/NH"], None, 10).await?;
        let mut entries = parse_windows_tasklist_csv(&output.stdout);
        enrich_windows_cpu(&mut entries).await;
        entries
    } else {
        let output =
            run_bounded_command("ps", &["-eo", "pid=,ppid=,user=,%cpu=,rss=,stat=,comm="], None, 10)
                .await?;
        parse_unix_ps_table(&output.stdout)
    };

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
    Ok(json!({
        "sort_by": sort_by,
        "count": items.len(),
        "total_matched": total_matched,
        "processes": items,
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

/// 执行受审批的进程与系统服务管理操作，完整覆盖 Go 1.0 的 `kill` / `kill_tree` / `service_*` 与兼容别名（Doc 08 §7.4）。
pub async fn exec_process_manage(args: &serde_json::Map<String, Value>) -> Result<Value, String> {
    let raw_action = args
        .get("action")
        .and_then(Value::as_str)
        .ok_or("E_TOOL_ARGUMENTS")?;
    let action = match raw_action {
        "terminate" | "kill" => "kill",
        "kill_tree" => "kill_tree",
        "service_status" => "service_status",
        "service_start" | "start" => "service_start",
        "service_stop" | "stop" => "service_stop",
        "service_restart" | "restart" => "service_restart",
        _ => return Err("E_TOOL_ARGUMENTS".into()),
    };

    match action {
        "kill" | "kill_tree" => {
            let pid = args
                .get("pid")
                .and_then(Value::as_u64)
                .filter(|p| *p > 4)
                .ok_or("E_TOOL_ARGUMENTS")?;
            let pid_s = pid.to_string();
            let out = if cfg!(windows) {
                if action == "kill_tree" {
                    run_bounded_command("taskkill", &["/T", "/F", "/PID", &pid_s], None, 10).await?
                } else {
                    run_bounded_command("taskkill", &["/F", "/PID", &pid_s], None, 10).await?
                }
            } else if action == "kill_tree" {
                let neg_pid = format!("-{pid_s}");
                let _ = run_bounded_command("kill", &["-TERM", &neg_pid], None, 5).await;
                tokio::time::sleep(Duration::from_millis(150)).await;
                run_bounded_command("kill", &["-KILL", &neg_pid], None, 5).await?
            } else {
                run_bounded_command("kill", &["-TERM", &pid_s], None, 10).await?
            };
            let new_state = if out.exit_code == 0 {
                "terminated"
            } else {
                "failed"
            };
            Ok(json!({
                "action": action,
                "target": pid_s,
                "pid": pid,
                "previous_state": "running",
                "new_state": new_state,
                "exit_code": out.exit_code,
                "stdout": out.stdout,
                "stderr": out.stderr,
            }))
        }
        "service_status" | "service_start" | "service_stop" | "service_restart" => {
            let name = args
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| {
                    !s.is_empty()
                        && s.len() <= 128
                        && s.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'@'))
                })
                .ok_or("E_TOOL_ARGUMENTS")?;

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
            let new_state = query_service_state(name).await;
            Ok(json!({
                "action": action,
                "target": name,
                "name": name,
                "previous_state": prev,
                "new_state": new_state,
                "exit_code": out.exit_code,
                "stdout": out.stdout,
                "stderr": out.stderr,
            }))
        }
        _ => Err("E_CAP_UNSUPPORTED".into()),
    }
}

/// 在明确审批后执行单次有超时上限与进程树清理保障的受限命令行（Doc 08 §7.7）。
pub async fn exec_shell(args: &serde_json::Map<String, Value>) -> Result<Value, String> {
    let command = args
        .get("command")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("E_TOOL_ARGUMENTS")?;
    let timeout_sec = args
        .get("timeout_sec")
        .and_then(Value::as_u64)
        .unwrap_or(30)
        .clamp(1, 300);
    let cwd = args.get("cwd").and_then(Value::as_str);
    let shell = args.get("shell").and_then(Value::as_str).unwrap_or("");
    let run_as = args
        .get("run_as")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let requested_identity = run_as.unwrap_or("current");
    if !matches!(requested_identity.to_ascii_lowercase().as_str(), "current" | "admin" | "system") {
        return Err("E_TOOL_ARGUMENTS: run_as must be current, admin, or system".into());
    }
    if requested_identity.eq_ignore_ascii_case("system") {
        // A string in an MCP payload must never silently claim a privileged identity.
        // The service/helper boundary is the only supported elevation mechanism.
        return Err("E_CAP_UNSUPPORTED: system identity requires the native service boundary".into());
    }
    if requested_identity.eq_ignore_ascii_case("admin") {
        return Err("E_CAP_UNSUPPORTED: admin identity requires the Windows helper token boundary".into());
    }
    let out = if cfg!(windows) {
        if shell.eq_ignore_ascii_case("powershell") {
            run_bounded_command(
                "powershell.exe",
                &["-NoProfile", "-NonInteractive", "-Command", command],
                cwd,
                timeout_sec,
            )
            .await?
        } else if shell.eq_ignore_ascii_case("pwsh") {
            run_bounded_command(
                "pwsh.exe",
                &["-NoProfile", "-NonInteractive", "-Command", command],
                cwd,
                timeout_sec,
            )
            .await?
        } else {
            run_bounded_command("cmd.exe", &["/C", command], cwd, timeout_sec).await?
        }
    } else if shell.eq_ignore_ascii_case("bash") {
        run_bounded_command("/bin/bash", &["-c", command], cwd, timeout_sec).await?
    } else {
        run_bounded_command("/bin/sh", &["-c", command], cwd, timeout_sec).await?
    };
    Ok(json!({
        "requested_run_as": requested_identity,
        "actual_run_as": "current",
        "exit_code": out.exit_code,
        "stdout": out.stdout,
        "stderr": out.stderr,
        "timed_out": out.timed_out,
        "truncated": out.truncated,
        "elapsed_ms": out.elapsed_ms,
    }))
}

/// 完整对齐 Go 1.0 `script.run`：支持 `content`/`script` 与 `path` 二选一、平台白名单解释器、参数数组、`keep_file` 与清理保障（Doc 08 §7.3）。
pub async fn exec_script(args: &serde_json::Map<String, Value>) -> Result<Value, String> {
    let inline_content = args
        .get("content")
        .or_else(|| args.get("script"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty());
    let file_path = args
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains('\0'));

    if inline_content.is_some() == file_path.is_some() {
        return Err("E_TOOL_ARGUMENTS: provide exactly one of `content` or `path`".into());
    }

    let timeout_sec = args
        .get("timeout_sec")
        .and_then(Value::as_u64)
        .unwrap_or(30)
        .clamp(1, 300);
    let cwd = args.get("cwd").and_then(Value::as_str);
    let keep_file = args
        .get("keep_file")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let extra_args: Vec<String> = args
        .get("args")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();

    let interp_raw = args
        .get("interpreter")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(if cfg!(windows) { "powershell" } else { "sh" });

    let (program, prefix_args, ext): (String, Vec<String>, String) = if cfg!(windows) {
        match interp_raw.to_ascii_lowercase().as_str() {
            "powershell" => (
                "powershell.exe".into(),
                vec!["-NoProfile".into(), "-ExecutionPolicy".into(), "Bypass".into(), "-File".into()],
                "ps1".into(),
            ),
            "pwsh" => ("pwsh.exe".into(), vec!["-NoProfile".into(), "-File".into()], "ps1".into()),
            "cmd" => ("cmd.exe".into(), vec!["/C".into()], "cmd".into()),
            "python" | "python3" => ("python.exe".into(), vec![], "py".into()),
            "auto" => resolve_interpreter(true)?,
            _ => return Err(format!("interpreter_not_found: unsupported interpreter `{interp_raw}`")),
        }
    } else {
        match interp_raw.to_ascii_lowercase().as_str() {
            "sh" => ("/bin/sh".into(), vec![], "sh".into()),
            "bash" => ("/bin/bash".into(), vec![], "sh".into()),
            "ash" => ("/bin/ash".into(), vec![], "sh".into()),
            "python" | "python3" => ("python3".into(), vec![], "py".into()),
            "auto" => resolve_interpreter(false)?,
            _ => return Err(format!("interpreter_not_found: unsupported interpreter `{interp_raw}`")),
        }
    };

    let (script_path, created_temp) = if let Some(existing) = file_path {
        let p = PathBuf::from(existing);
        if !p.is_file() {
            return Err("path_invalid: script file does not exist".into());
        }
        (p, false)
    } else {
        let tmp = std::env::temp_dir().join(format!("gh-script-{}.{ext}", new_id()));
        fs::write(&tmp, inline_content.unwrap().as_bytes())
            .map_err(|e| map_io_error("E_FS_IO", &e))?;
        (tmp, true)
    };

    let script_path_str = script_path.to_string_lossy().into_owned();
    let mut owned_args: Vec<String> = prefix_args;
    owned_args.push(script_path_str.clone());
    owned_args.extend(extra_args);
    let arg_refs: Vec<&str> = owned_args.iter().map(String::as_str).collect();

    let res = run_bounded_command(&program, &arg_refs, cwd, timeout_sec).await;
    let cleanup_requested = !keep_file;
    let cleanup_allowed = created_temp || is_script_cleanup_path_allowed(&script_path);
    let cleanup_error = if cleanup_requested && cleanup_allowed {
        match fs::remove_file(&script_path) {
            Ok(()) => None,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
            Err(err) => {
                tracing::warn!(error = %err, path = %script_path_str, "failed to clean up script");
                Some(err.to_string())
            }
        }
    } else if cleanup_requested {
        Some("script path is outside the permitted cleanup roots".to_owned())
    } else {
        None
    };

    let out = res.map_err(|e| {
        if e.contains("program not found") || e.contains("No such file") || e.contains("os error 2")
        {
            if let Some(cleanup) = &cleanup_error {
                format!("interpreter_not_found: {program}; cleanup_error: {cleanup}")
            } else {
                format!("interpreter_not_found: {program}")
            }
        } else {
            if let Some(cleanup) = &cleanup_error {
                format!("{e}; cleanup_error: {cleanup}")
            } else {
                e
            }
        }
    })?;
    Ok(json!({
        "interpreter": if interp_raw.eq_ignore_ascii_case("auto") { program } else { interp_raw.to_owned() },
        "script_path": if created_temp && keep_file { Some(script_path_str) } else { file_path.map(str::to_owned) },
        "script_kept": keep_file || cleanup_error.is_some(),
        "cleanup_error": cleanup_error,
        "exit_code": out.exit_code,
        "stdout": out.stdout,
        "stderr": out.stderr,
        "timed_out": out.timed_out,
        "truncated": out.truncated,
        "elapsed_ms": out.elapsed_ms,
    }))
}

/// Existing caller-provided scripts are removed only from explicitly managed
/// scratch roots. This preserves the `keep_file=false` contract without making
/// an arbitrary filesystem path a deletion primitive.
fn is_script_cleanup_path_allowed(path: &Path) -> bool {
    let Ok(candidate) = path.canonicalize() else { return false };
    let mut roots = vec![std::env::temp_dir()];
    if let Ok(root) = std::env::var("GH_SCRIPT_ROOT") {
        if !root.trim().is_empty() { roots.push(PathBuf::from(root)); }
    }
    roots.into_iter().filter_map(|root| root.canonicalize().ok()).any(|root| {
        candidate == root || candidate.starts_with(root.join(""))
    })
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

/// Select an installed interpreter from a fixed executable allowlist.
fn resolve_interpreter(windows: bool) -> Result<(String, Vec<String>, String), String> {
    let candidates: &[(&str, &[&str], &str)] = if windows {
        &[("powershell.exe", &["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"], "ps1"),
          ("pwsh.exe", &["-NoProfile", "-File"], "ps1"), ("cmd.exe", &["/C"], "cmd"),
          ("python.exe", &[], "py")]
    } else {
        &[("/bin/sh", &[], "sh"), ("/bin/bash", &[], "sh"), ("/bin/ash", &[], "sh"), ("python3", &[], "py")]
    };
    for (program, args, ext) in candidates {
        let available = if program.starts_with('/') { Path::new(program).is_file() } else {
            std::env::var_os("PATH").map(|path| std::env::split_paths(&path).any(|p| p.join(program).is_file())).unwrap_or(false)
        };
        if available { return Ok(((*program).into(), args.iter().map(|s| (*s).into()).collect(), (*ext).into())); }
    }
    Err("interpreter_not_found: no approved interpreter installed".into())
}

/// 启动带超时、输出字节上限及完整进程树强杀保障（Windows `taskkill /T /F` / Unix 进程组清理）的受限子进程命令。
pub async fn run_bounded_command(
    program: &str,
    args: &[&str],
    cwd: Option<&str>,
    timeout_sec: u64,
) -> Result<LocalExecOutput, String> {
    let started = Instant::now();
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(dir) = cwd.filter(|s| !s.trim().is_empty()) {
        cmd.current_dir(dir);
    }
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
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
        .map_err(|err| format!("E_EXEC_FAILED: {err}"))?;
    let pid = child.id();
    #[cfg(windows)]
    let _job = WindowsJob::attach(&child);
    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();

    let read_out = tokio::spawn(async move {
        let mut buf = Vec::new();
        let mut truncated = false;
        if let Some(mut r) = stdout_pipe.take() {
            let mut chunk = [0u8; 4096];
            while let Ok(n) = r.read(&mut chunk).await {
                if n == 0 {
                    break;
                }
                let remain = MAX_TOOL_OUTPUT_BYTES.saturating_sub(buf.len());
                if remain > 0 {
                    buf.extend_from_slice(&chunk[..n.min(remain)]);
                }
                if n > remain {
                    truncated = true;
                }
            }
        }
        (buf, truncated)
    });
    let read_err = tokio::spawn(async move {
        let mut buf = Vec::new();
        let mut truncated = false;
        if let Some(mut r) = stderr_pipe.take() {
            let mut chunk = [0u8; 4096];
            while let Ok(n) = r.read(&mut chunk).await {
                if n == 0 {
                    break;
                }
                let remain = MAX_TOOL_OUTPUT_BYTES.saturating_sub(buf.len());
                if remain > 0 {
                    buf.extend_from_slice(&chunk[..n.min(remain)]);
                }
                if n > remain {
                    truncated = true;
                }
            }
        }
        (buf, truncated)
    });

    match tokio::time::timeout(Duration::from_secs(timeout_sec), child.wait()).await {
        Ok(Ok(status)) => {
            let (out_b, out_trunc) = read_out.await.unwrap_or_default();
            let (err_b, err_trunc) = read_err.await.unwrap_or_default();
            Ok(LocalExecOutput {
                exit_code: status.code().unwrap_or(-1),
                stdout: String::from_utf8_lossy(&out_b).into_owned(),
                stderr: String::from_utf8_lossy(&err_b).into_owned(),
                timed_out: false,
                truncated: out_trunc || err_trunc,
                elapsed_ms: started.elapsed().as_millis() as u64,
            })
        }
        Ok(Err(err)) => Err(format!("E_EXEC_FAILED: {err}")),
        Err(_) => {
            // 超时时清理整个子进程树，防止后台孤儿进程残留。
            if let Some(p) = pid {
                terminate_process_tree(p).await;
            }
            let _ = child.kill().await;
            let _ = child.wait().await;
            let (out_b, out_trunc) = read_out.await.unwrap_or_default();
            let (err_b, err_trunc) = read_err.await.unwrap_or_default();
            let mut stderr = String::from_utf8_lossy(&err_b).into_owned();
            if !stderr.is_empty() {
                stderr.push('\n');
            }
            stderr.push_str("command timed out; process tree terminated");
            Ok(LocalExecOutput {
                exit_code: -1,
                stdout: String::from_utf8_lossy(&out_b).into_owned(),
                stderr,
                timed_out: true,
                truncated: out_trunc || err_trunc,
                elapsed_ms: started.elapsed().as_millis() as u64,
            })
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

    /// 校验 `fs.list` glob/recursive、`fs.read` 行与字节截断、`fs.write` append/create_only 语义对齐。
    #[test]
    fn fs_tools_honor_unified_schemas_and_limits() {
        let dir = tempfile::TempDir::new().unwrap();
        let file = dir.path().join("sub").join("demo.txt");

        let mut w_args = serde_json::Map::new();
        w_args.insert("path".into(), json!(file.to_string_lossy()));
        w_args.insert("content".into(), json!("line1\nline2\n"));
        w_args.insert("create_only".into(), json!(true));
        let wr = exec_fs_write(&w_args).unwrap();
        assert_eq!(wr["mode"], "create_new");

        // 再次 create_only 必须返回 already_exists。
        let dup = exec_fs_write(&w_args).unwrap_err();
        assert!(dup.starts_with("already_exists"));

        // 追加写入
        let mut a_args = serde_json::Map::new();
        a_args.insert("path".into(), json!(file.to_string_lossy()));
        a_args.insert("content".into(), json!("line3\n"));
        a_args.insert("append".into(), json!(true));
        exec_fs_write(&a_args).unwrap();

        // 分行 + max_bytes 读取
        let mut r_args = serde_json::Map::new();
        r_args.insert("path".into(), json!(file.to_string_lossy()));
        r_args.insert("offset_line".into(), json!(2));
        r_args.insert("max_lines".into(), json!(1));
        let rd = exec_fs_read(&r_args).unwrap();
        assert_eq!(rd["content"], "line2\n");
        assert_eq!(rd["truncated"], true);
        assert_eq!(rd["next_offset"], 3);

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
