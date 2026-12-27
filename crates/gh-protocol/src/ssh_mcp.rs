//! Single MCP contract for authenticated SSH transports. Connection and host-key
//! checks remain with the caller. No command is retried by this adapter.
use base64::Engine as _;
use serde_json::{json, Value};

// Limit each pipe while draining both to EOF. Reserve space for the JSON envelope.
pub const OUTPUT_LIMIT: usize = 96 << 10;

fn direct_shell_quote(raw: &str) -> String {
    format!("'{}'", raw.replace('\'', "'\\''"))
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

pub async fn execute<F, Fut>(
    tool_name: &str,
    args: &serde_json::Map<String, Value>,
    approved: bool,
    timeout_sec: u64,
    os_version: &str,
    arch: &str,
    host_key_fp: &str,
    run: F,
) -> Result<Value, String>
where
    F: Fn(String, u64) -> Fut,
    Fut: std::future::Future<Output = Result<(i32, String, String), String>>,
{
    crate::validate_base_tool(
        tool_name,
        Value::Object(args.clone()).to_string().as_bytes(),
    )?;
    let started = std::time::Instant::now();
    let result_json = match tool_name {
        crate::TOOL_STATUS => {
            let (code, stdout, stderr) = run("uname -a && uptime".into(), 15).await?;
            if code != 0 {
                return Err(format!("{}: {}", crate::E_SSH_REMOTE_FAILED, stderr));
            }
            json!({
                "platform": "linux",
                "os_version": os_version,
                "arch": arch,
                "host_key_fp": host_key_fp,
                "uptime": stdout.trim(),
                "status": "ready",
            })
        }
        crate::TOOL_FS_LIST => {
            let path = args
                .get("path")
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.trim().is_empty() && !s.contains('\0'))
                .ok_or("E_TOOL_ARGUMENTS")?;
            let limit = args
                .get("limit")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(200)
                .clamp(1, 500);
            let recursive = args
                .get("recursive")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let pattern = args
                .get("pattern")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            // NUL-delimited paths preserve spaces, tabs and line breaks.
            let depth = if recursive { "" } else { " -maxdepth 1" };
            let filter = pattern
                .map(|s| format!(" -name {}", direct_shell_quote(s)))
                .unwrap_or_default();
            // Emit each metadata/path pair from the same process, including on BusyBox.
            let record = r#"for f do
                m=$(stat -c '%f %s %Y' "$f") || continue
                printf '%s\n%s\000' "$m" "$f"
            done"#;
            let cmd=format!("CDPATH='' cd {} && find . -mindepth 1{depth}{filter} -exec sh -c {} sh {{}} + | head -c {}",
                direct_shell_quote(path),direct_shell_quote(record),OUTPUT_LIMIT+1);
            let (code, stdout, stderr) = run(cmd, 20).await?;
            if code != 0 || (!stderr.is_empty() && stdout.is_empty()) {
                return Err(crate::E_SSH_REMOTE_FAILED.into());
            }
            let mut entries = Vec::new();
            let mut truncated = !stderr.is_empty()
                || stdout.len() > OUTPUT_LIMIT
                || !stdout.is_empty() && !stdout.ends_with('\0');
            for raw in stdout.split_inclusive('\0') {
                if entries.len() >= limit as usize {
                    truncated = true;
                    break;
                }
                let Some((meta, rel)) = raw.strip_suffix('\0').and_then(|s| s.split_once('\n'))
                else {
                    truncated = true;
                    break;
                };
                let mut fields = meta.split_whitespace();
                let mode = u32::from_str_radix(fields.next().unwrap_or(""), 16).unwrap_or_default();
                let size = fields.next().and_then(|s| s.parse::<u64>().ok());
                let rel = rel.strip_prefix("./").unwrap_or(rel);
                entries.push(json!({"path":rel,"name":rel.rsplit('/').next().unwrap_or(rel),
                    "size":size,"is_dir":mode&0xf000==0x4000,"mod_time":fields.next().unwrap_or("")}));
            }
            json!({"path":path,"entries":entries,"count":entries.len(),"truncated":truncated})
        }
        crate::TOOL_FS_READ => {
            let path = args
                .get("path")
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.trim().is_empty() && !s.contains('\0'))
                .ok_or("E_TOOL_ARGUMENTS")?;
            let offset = args
                .get("offset_line")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(1)
                .max(1);
            let max_lines = args
                .get("max_lines")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(200)
                .clamp(1, 2000);
            let end_line = offset.saturating_add(max_lines).saturating_sub(1);
            let cmd=format!("test -f {p} && awk 'END {{print NR}}' < {p} && sed -n '{offset},{end_line}p' < {p}",p=direct_shell_quote(path));
            let (code, stdout, _) = run(cmd, 20).await?;
            if code != 0 || stdout.contains('\0') {
                return Err(crate::E_SSH_REMOTE_FAILED.into());
            }
            let (count, content) = stdout.split_once('\n').ok_or(crate::E_SSH_REMOTE_FAILED)?;
            let total = count
                .parse::<u64>()
                .map_err(|_| crate::E_SSH_REMOTE_FAILED)?;
            // Do not advance past a line cut by the output cap.
            let content = if stdout.len() > OUTPUT_LIMIT {
                let end = content.rfind('\n').ok_or("E_FS_LINE_TOO_LONG")?;
                &content[..=end]
            } else {
                content
            };
            let lines = content.lines().count() as u64;
            let more = offset.saturating_sub(1).saturating_add(lines) < total;
            if more && lines == 0 {
                return Err("E_FS_IO".into());
            }
            json!({"path":path,"offset_line":offset,"content":content,"total_lines":total,
                "lines_returned":lines,"truncated":more,"next_offset":if more {Some(offset.saturating_add(lines))} else {None}})
        }
        crate::TOOL_FS_WRITE => {
            if !approved {
                return Err("E_CONFIRM_REQUIRED".into());
            }
            let path = args
                .get("path")
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.trim().is_empty() && !s.contains('\0'))
                .ok_or("E_TOOL_ARGUMENTS")?;
            let content = args
                .get("content")
                .and_then(serde_json::Value::as_str)
                .ok_or("E_TOOL_ARGUMENTS")?;
            let append = args.get("mode").and_then(serde_json::Value::as_str) == Some("append");
            let b64 = base64::engine::general_purpose::STANDARD.encode(content.as_bytes());
            let q = direct_shell_quote(path);
            let dir = format!(r#""$(dirname -- {q})""#);
            let decode = format!("printf '%s' {} | base64 -d", direct_shell_quote(&b64));
            // Decode into a private sibling first. A failed transfer must not truncate an existing file.
            let publish = if append {
                format!(r#"cat "$tmp" >> {q}"#)
            } else {
                format!(
                    r#"if [ -e {q} ]; then
                    [ -f {q} ] && [ -w {q} ] || exit 1
                    [ "$(stat -c '%u:%g' -- {q})" = "$(stat -c '%u:%g' -- "$tmp")" ] || exit 1
                    chmod "$(stat -c '%a' -- {q})" "$tmp" || exit 1
                fi
                mv -f -- "$tmp" {q}"#
                )
            };
            let cmd = format!(
                r#"umask 077
                mkdir -p -- {dir} && [ ! -L {q} ] && [ ! -d {q} ] || exit 1
                tmp=$(mktemp {dir}/.gh-mcp.XXXXXXXX) || exit 1
                trap 'rm -f -- "$tmp"' EXIT
                {decode} > "$tmp" || exit 1
                {publish}"#
            );
            let (code, _, stderr) = run(cmd, 25).await?;
            if code != 0 {
                return Err(format!("{}: {}", crate::E_SSH_REMOTE_FAILED, stderr));
            }
            json!({
                "status": "ok",
                "path": path,
                "bytes_written": content.len(),
                "mode": if append { "append" } else { "overwrite" },
            })
        }
        crate::TOOL_FS_MANAGE => {
            let action = args
                .get("action")
                .and_then(Value::as_str)
                .ok_or("E_TOOL_ARGUMENTS")?;
            let path = args
                .get("path")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty() && !s.contains('\0'))
                .ok_or("E_TOOL_ARGUMENTS")?;
            let is_write = !matches!(action, "stat" | "search");
            if is_write && !approved {
                return Err("E_CONFIRM_REQUIRED".into());
            }
            let q = direct_shell_quote(path);
            let recursive = args.get("recursive").and_then(Value::as_bool).unwrap_or(false);
            let overwrite = args.get("overwrite").and_then(Value::as_bool).unwrap_or(false);
            match action {
                "stat" => {
                    let cmd = format!(
                        "if [ ! -e {q} ] && [ ! -L {q} ]; then printf 'MISSING\\n'; exit 0; fi\n\
                         if [ -L {q} ]; then t='symlink'; elif [ -d {q} ]; then t='dir'; elif [ -f {q} ]; then t='file'; else t='other'; fi\n\
                         sz=$(stat -c '%s' -- {q} 2>/dev/null || wc -c < {q} 2>/dev/null || printf '0')\n\
                         mt=$(stat -c '%Y' -- {q} 2>/dev/null || printf '0')\n\
                         printf 'OK\\t%s\\t%s\\t%s\\n' \"$t\" \"$sz\" \"$mt\""
                    );
                    let (code, stdout, stderr) = run(cmd, 15).await?;
                    if code != 0 {
                        return Err(format!("{}: {}", crate::E_SSH_REMOTE_FAILED, stderr));
                    }
                    let line = stdout.lines().next().unwrap_or("");
                    if line == "MISSING" {
                        json!({"action": "stat", "path": path, "exists": false})
                    } else {
                        let cols: Vec<&str> = line.split('\t').collect();
                        let kind = cols.get(1).copied().unwrap_or("other");
                        let size = cols.get(2).and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
                        let mod_time = cols.get(3).and_then(|s| s.parse::<i64>().ok()).map(|s| s.saturating_mul(1000)).unwrap_or(0);
                        json!({
                            "action": "stat",
                            "path": path,
                            "exists": true,
                            "is_file": kind == "file",
                            "is_dir": kind == "dir",
                            "is_symlink": kind == "symlink",
                            "size": size,
                            "mod_time": mod_time,
                        })
                    }
                }
                "mkdir" => {
                    let (code, _, stderr) = run(format!("mkdir -p -- {q}"), 15).await?;
                    if code != 0 {
                        return Err(format!("{}: {}", crate::E_SSH_REMOTE_FAILED, stderr));
                    }
                    json!({"status": "ok", "action": "mkdir", "path": path})
                }
                "move" | "copy" => {
                    let target = args
                        .get("target_path")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty() && !s.contains('\0'))
                        .ok_or("E_TOOL_ARGUMENTS")?;
                    let qt = direct_shell_quote(target);
                    let guard = if overwrite {
                        String::new()
                    } else {
                        format!("[ ! -e {qt} ] && [ ! -L {qt} ] || {{ echo 'already_exists' >&2; exit 2; }}; ")
                    };
                    let dir = format!(r#"mkdir -p -- "$(dirname -- {qt})""#);
                    let op = if action == "move" {
                        format!("mv -f -- {q} {qt}")
                    } else if recursive {
                        format!("cp -R -- {q} {qt}")
                    } else {
                        format!("[ ! -d {q} ] || {{ echo 'directory_requires_recursive' >&2; exit 3; }}; cp -- {q} {qt}")
                    };
                    let (code, _, stderr) = run(format!("{guard}{dir} && {op}"), 30).await?;
                    if code != 0 {
                        return Err(format!("{}: {}", crate::E_SSH_REMOTE_FAILED, stderr.trim()));
                    }
                    json!({"status": "ok", "action": action, "path": path, "target_path": target})
                }
                "delete" => {
                    if path.trim() == "/" {
                        return Err("E_TOOL_ARGUMENTS".into());
                    }
                    let cmd = if recursive {
                        format!("rm -rf -- {q}")
                    } else {
                        format!("if [ -d {q} ] && [ ! -L {q} ]; then rmdir -- {q}; else rm -f -- {q}; fi")
                    };
                    let (code, _, stderr) = run(cmd, 25).await?;
                    if code != 0 {
                        return Err(format!("{}: {}", crate::E_SSH_REMOTE_FAILED, stderr.trim()));
                    }
                    json!({"status": "ok", "action": "delete", "path": path, "recursive": recursive})
                }
                "search" => {
                    let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(50).clamp(1, 200);
                    let pattern = args.get("pattern").and_then(Value::as_str).unwrap_or("").trim();
                    let contains = args.get("contains").and_then(Value::as_str).unwrap_or("");
                    let name_arg = if pattern.is_empty() {
                        String::new()
                    } else {
                        format!("-iname {}", direct_shell_quote(pattern))
                    };
                    let cmd = if contains.is_empty() {
                        format!(
                            "find {q} -mindepth 1 {name_arg} 2>/dev/null | head -n {}",
                            limit + 1
                        )
                    } else {
                        let qc = direct_shell_quote(contains);
                        format!(
                            "find {q} -type f {name_arg} -size -1024k -print0 2>/dev/null | xargs -0 grep -l -F -- {qc} 2>/dev/null | head -n {}",
                            limit + 1
                        )
                    };
                    let (code, stdout, _) = run(cmd, 25).await?;
                    if code != 0 && stdout.trim().is_empty() {
                        json!({"action": "search", "path": path, "count": 0, "truncated": false, "matches": []})
                    } else {
                        let mut items: Vec<Value> = stdout
                            .lines()
                            .filter(|l| !l.trim().is_empty())
                            .map(|l| json!({"path": l}))
                            .collect();
                        let truncated = items.len() > limit as usize;
                        items.truncate(limit as usize);
                        json!({
                            "action": "search",
                            "path": path,
                            "count": items.len(),
                            "truncated": truncated,
                            "matches": items
                        })
                    }
                }
                _ => return Err("E_TOOL_ARGUMENTS".into()),
            }
        }
        crate::TOOL_PROCESSES => {
            let limit = args
                .get("limit")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(50)
                .clamp(1, 300);
            let (code,stdout,_)=run(r#"LC_ALL=C ps -eo pid=,ppid=,user=,%cpu=,rss=,stat=,comm= 2>/dev/null ||
                awk '/^Name:/ {n=substr($0,7)} /^Pid:/ {p=$2} /^PPid:/ {pp=$2} /^Uid:/ {u=$2}
                /^State:/ {s=$2} /^VmRSS:/ {m=$2}
                /^voluntary_ctxt_switches:/ {if(p)print p,pp,u,"-",m+0,s,n; p=m=0}' /proc/[0-9]*/status"#.into(),15).await?;
            if code != 0 {
                return Err(crate::E_SSH_REMOTE_FAILED.into());
            }
            let filter = args
                .get("filter")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_lowercase();
            let mut rows:Vec<Value>=stdout.lines().filter_map(|line|{
                let mut f=line.split_whitespace();
                let pid=f.next()?.parse::<u64>().ok()?;
                let ppid=f.next()?.parse::<u64>().ok();
                let user=f.next()?;
                let cpu=f.next()?.parse::<f64>().ok();
                let memory=f.next()?.parse::<f64>().ok().map(|n|n/1024.0);
                let state=f.next()?;
                let name=f.collect::<Vec<_>>().join(" ");
                if !name.to_lowercase().contains(&filter) && !pid.to_string().contains(&filter)
                    && !user.to_lowercase().contains(&filter){return None;}
                Some(json!({"pid":pid,"ppid":ppid,"user":user,"name":name,"cpu_pct":cpu,"memory_mb":memory,"state":state}))
            }).collect();
            let key = args
                .get("sort_by")
                .and_then(Value::as_str)
                .unwrap_or("memory");
            rows.sort_by(|a, b| {
                let pid = a["pid"].as_u64().cmp(&b["pid"].as_u64());
                match key {
                    "pid" => pid,
                    "name" => a["name"].as_str().cmp(&b["name"].as_str()).then(pid),
                    _ => {
                        let k = if key == "cpu" { "cpu_pct" } else { "memory_mb" };
                        b[k].as_f64()
                            .unwrap_or(-1.0)
                            .total_cmp(&a[k].as_f64().unwrap_or(-1.0))
                            .then(pid)
                    }
                }
            });
            let total = rows.len();
            rows.truncate(limit as usize);
            json!({"total_count":total,"processes":rows,"truncated":total>limit as usize||stdout.len()>OUTPUT_LIMIT})
        }
        crate::TOOL_PROCESS_MANAGE => {
            let action = args
                .get("action")
                .and_then(serde_json::Value::as_str)
                .ok_or("E_TOOL_ARGUMENTS")?;
            if action != "service_status" && !approved {
                return Err("E_CONFIRM_REQUIRED".into());
            }
            let cmd = match action {
                "kill" => {
                    if let Some(pid) = args
                        .get("pid")
                        .and_then(serde_json::Value::as_u64)
                        .filter(|p| *p >= 1 && *p <= i32::MAX as u64)
                    {
                        format!("kill -TERM {pid}")
                    } else if let Some(name) = args
                        .get("name")
                        .and_then(serde_json::Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        format!(
                            "pkill -TERM -x -- {}",
                            direct_shell_quote(&regex::escape(name))
                        )
                    } else {
                        return Err("E_TOOL_ARGUMENTS".into());
                    }
                }
                "kill_tree" => {
                    let pid = args
                        .get("pid")
                        .and_then(serde_json::Value::as_u64)
                        .filter(|p| *p >= 1)
                        .ok_or("E_TOOL_ARGUMENTS")?;
                    if pid <= 1 || pid > i32::MAX as u64 {
                        return Err("E_TOOL_ARGUMENTS".into());
                    }
                    // Only address a group when the selected process is its leader.
                    format!(
                        r#"[ "$(ps -o pgid= -p {pid} | tr -d ' ')" = "{pid}" ] && kill -TERM -- -{pid}"#
                    )
                }
                "service_status" | "service_start" | "service_stop" | "service_restart" => {
                    let name = args
                        .get("name")
                        .and_then(serde_json::Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && !s.starts_with('-'))
                        .ok_or("E_TOOL_ARGUMENTS")?;
                    let sub = match action {
                        "service_status" => "is-active",
                        "service_start" => "start",
                        "service_stop" => "stop",
                        _ => "restart",
                    };
                    format!(
                        "if command -v systemctl >/dev/null 2>&1; then systemctl {sub} {n}; elif command -v rc-service >/dev/null 2>&1; then rc-service {n} {a}; else service {n} {a}; fi",
                        n = direct_shell_quote(name),
                        a = if action == "service_status" { "status" } else { sub }
                    )
                }
                _ => return Err("E_TOOL_ARGUMENTS".into()),
            };
            let (code, stdout, stderr) = run(cmd, 25).await?;
            if action == "service_status" && code == 3 && stdout.trim() == "inactive" {
                json!({"action":action,"state":"inactive","status":"ok"})
            } else {
                json!({ "action": action, "exit_code": code, "stdout": stdout, "stderr": stderr })
            }
        }
        crate::TOOL_SHELL_EXEC => {
            if !approved {
                return Err("E_CONFIRM_REQUIRED".into());
            }
            let command = args
                .get("command")
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .ok_or("E_TOOL_ARGUMENTS")?;
            let req_timeout = args
                .get("timeout_sec")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(60)
                .clamp(1, 600);
            let cwd_prefix = args
                .get("cwd")
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(|d| format!("cd {} && ", direct_shell_quote(d)))
                .unwrap_or_default();
            let shell = match args.get("shell").and_then(Value::as_str).unwrap_or("sh") {
                "" | "sh" => "sh",
                "ash" => "ash",
                "bash" => "bash",
                _ => return Err("E_CAP_UNSUPPORTED".into()),
            };
            if args
                .get("run_as")
                .and_then(Value::as_str)
                .is_some_and(|s| !matches!(s, "" | "current"))
            {
                return Err("E_CAP_UNSUPPORTED".into());
            }
            let full = format!("{cwd_prefix}{shell} -c {}", direct_shell_quote(command));
            let (code, stdout, stderr) = run(full, req_timeout.min(timeout_sec)).await?;
            let truncated = stdout.len() > OUTPUT_LIMIT || stderr.len() > OUTPUT_LIMIT;
            json!({ "exit_code": code, "stdout": truncate_utf8(&stdout, OUTPUT_LIMIT), "stderr": truncate_utf8(&stderr, OUTPUT_LIMIT),
                "duration_ms": started.elapsed().as_millis() as u64, "truncated": truncated,
                "shell": shell })
        }
        crate::TOOL_SCRIPT_RUN => {
            if !approved {
                return Err("E_CONFIRM_REQUIRED".into());
            }
            let content = args
                .get("content")
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.is_empty());
            let path = args
                .get("path")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if content.is_none() && path.is_none() {
                return Err("E_TOOL_ARGUMENTS".into());
            }
            let req_timeout = args
                .get("timeout_sec")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(120)
                .clamp(1, 600);
            let raw_interp = args
                .get("interpreter")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("auto");
            let interp = match raw_interp {
                "" | "auto" => {
                    if path.is_some_and(|p| p.ends_with(".py")) {
                        "python3"
                    } else {
                        "/bin/sh"
                    }
                }
                "sh" => "/bin/sh",
                "bash" => "/bin/bash",
                "ash" => "/bin/ash",
                "python" | "python3" => "python3",
                other => return Err(format!("interpreter_not_found: {other}")),
            };
            let keep_file = args
                .get("keep_file")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(true);
            let cwd_prefix = args
                .get("cwd")
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(|d| format!("cd {} && ", direct_shell_quote(d)))
                .unwrap_or_default();
            let extra_args: String = args
                .get("args")
                .and_then(serde_json::Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(serde_json::Value::as_str)
                        .map(|a| format!(" {}", direct_shell_quote(a)))
                        .collect()
                })
                .unwrap_or_default();
            // Never unlink an existing user script, even when keep_file=false.
            let full = match (path, content) {
                (Some(p), None) => {
                    format!("{cwd_prefix}{interp} {}{extra_args}", direct_shell_quote(p))
                }
                (None, Some(text)) => {
                    let encoded = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
                    let source = if interp == "python3" { "-" } else { "-s --" };
                    format!(
                        "{cwd_prefix}printf '%s' {} | base64 -d | {interp} {source}{extra_args}",
                        direct_shell_quote(&encoded)
                    )
                }
                (Some(p), Some(text)) => {
                    let encoded = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
                    let q = direct_shell_quote(p);
                    let cleanup = if keep_file {
                        String::new()
                    } else {
                        format!("; rc=$?; rm -f -- {q}; exit $rc")
                    };
                    format!("{cwd_prefix}umask 077 && mkdir -p -- \"$(dirname -- {q})\" && (set -C; printf '%s' {} | base64 -d > {q}) || exit 1; {interp} {q}{extra_args}{cleanup}",direct_shell_quote(&encoded))
                }
                _ => return Err("E_TOOL_ARGUMENTS".into()),
            };
            let (code, stdout, stderr) = run(full, req_timeout.min(timeout_sec)).await?;
            let truncated = stdout.len() > OUTPUT_LIMIT || stderr.len() > OUTPUT_LIMIT;
            json!({ "exit_code": code, "stdout": truncate_utf8(&stdout, OUTPUT_LIMIT), "stderr": truncate_utf8(&stderr, OUTPUT_LIMIT),
                "duration_ms": started.elapsed().as_millis() as u64, "truncated": truncated,
                "script_path": args.get("path"), "shell": interp.rsplit('/').next().unwrap_or(interp) })
        }
        _ => return Err("E_CAP_UNSUPPORTED".into()),
    };

    if result_json.to_string().len() > crate::MAX_TOOL_DATA_SIZE {
        return Err("E_TOOL_RESULT_TOO_LARGE".into());
    }
    Ok(result_json)
}
