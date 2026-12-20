//! Core 侧 SSH Agent 代理中转与远程工具执行器：完成真实 HostKey 校验、认证、uname 探测、远程 MCP 工具与连接代隔离（对齐 Doc 08 第 3 节）。

use std::fs;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::Ordering;
use std::time::Duration;

use base64::Engine as _;
use gh_protocol::{
    normalize_host_key_fingerprint, ConnState, SshConnectPayload, SshDisconnectPayload,
    SshMcpCallPayload, SshMcpResultPayload, SshSessionPhase, SshStatePayload,
    E_SSH_AUTH_FAILED, E_SSH_DISCONNECTED, E_SSH_HOST_KEY_MISMATCH, E_SSH_HOST_KEY_UNCONFIRMED,
    E_SSH_KEEPALIVE_TIMEOUT, E_SSH_PRIVATE_KEY_INVALID, E_SSH_REMOTE_FAILED, SSH_AUTH_PASSWORD,
    SSH_AUTH_PRIVATE_KEY, TOOL_FS_LIST, TOOL_FS_READ, TOOL_FS_WRITE, TOOL_PROCESSES,
    TOOL_PROCESS_MANAGE, TOOL_SCRIPT_RUN, TOOL_SHELL_EXEC, TOOL_STATUS,
};
use serde_json::{json, value::to_raw_value, Value};
use sha2::{Digest, Sha256};
use tokio::process::Command;
#[cfg(windows)]
use std::os::windows::process::CommandExt;

use crate::integrations::ssh_relay_models::{CoreSshRelayManager, CoreSshTargetSession};

/// 单次远程 SSH 命令输出字节上限（64 KiB）。
const MAX_SSH_OUTPUT_BYTES: usize = 64 << 10;

/// 临时凭据与 `known_hosts` 隔离目录守卫，离开作用域自动彻底擦除敏感文件。
struct TempSshAuthDir {
    dir: PathBuf,
    known_hosts: PathBuf,
    key_file: Option<PathBuf>,
    askpass_file: Option<PathBuf>,
}

impl Drop for TempSshAuthDir {
    fn drop(&mut self) {
        if let Some(ref k) = self.key_file {
            let _ = fs::write(k, vec![0u8; 64]);
            let _ = fs::remove_file(k);
        }
        if let Some(ref a) = self.askpass_file {
            let _ = fs::write(a, vec![0u8; 64]);
            let _ = fs::remove_file(a);
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl CoreSshRelayManager {
    /// 创建新的 Core SSH 代理中转管理器。
    pub fn new() -> Self {
        Self::default()
    }

    /// 处理控制端下发的 `ssh.connect`：执行真实 HostKey 采集/比对、私钥或密码认证与 `uname` 探测并返回 `SshStatePayload`。
    pub async fn handle_connect(&self, req: SshConnectPayload) -> SshStatePayload {
        let gen = if req.generation > 0 {
            req.generation
        } else {
            self.next_gen.fetch_add(1, Ordering::SeqCst) + 1
        };

        let make_state = |state: ConnState,
                          phase: SshSessionPhase,
                          os_version: String,
                          arch: String,
                          host_key_fp: String,
                          error: String| SshStatePayload {
            ssh_device_id: req.ssh_device_id.clone(),
            attempt_id: req.attempt_id.clone(),
            generation: gen,
            state,
            phase: phase.as_str().to_owned(),
            os_version,
            arch,
            host_key_fp,
            error,
        };

        if req.host.trim().is_empty() || req.port == 0 || req.username.trim().is_empty() {
            return make_state(
                ConnState::Offline,
                SshSessionPhase::Failed,
                String::new(),
                String::new(),
                String::new(),
                "E_TOOL_ARGUMENTS".into(),
            );
        }
        if req.auth_kind == SSH_AUTH_PRIVATE_KEY && !looks_like_private_key(&req.secret) {
            return make_state(
                ConnState::Offline,
                SshSessionPhase::Failed,
                String::new(),
                String::new(),
                String::new(),
                E_SSH_PRIVATE_KEY_INVALID.into(),
            );
        }

        // 1. 采集真实远端 SSH 公钥并计算标准 `SHA256:<base64>` 主机指纹。
        let (known_host_line, observed_fp) = match scan_ssh_host_key(&req.host, req.port).await {
            Ok(pair) => pair,
            Err(err) => {
                return make_state(
                    ConnState::Offline,
                    SshSessionPhase::Failed,
                    String::new(),
                    String::new(),
                    String::new(),
                    err,
                );
            }
        };

        let expected_fp = normalize_host_key_fingerprint(&req.host_key_fp);
        if !expected_fp.is_empty() && expected_fp != observed_fp {
            return make_state(
                ConnState::Offline,
                SshSessionPhase::Failed,
                String::new(),
                String::new(),
                observed_fp,
                E_SSH_HOST_KEY_MISMATCH.into(),
            );
        }
        if expected_fp.is_empty() && !req.confirm_host_key {
            return make_state(
                ConnState::Offline,
                SshSessionPhase::AwaitingHostKey,
                String::new(),
                String::new(),
                observed_fp,
                E_SSH_HOST_KEY_UNCONFIRMED.into(),
            );
        }

        // 2. 执行真实 SSH 认证与远端 `uname` 探测（仅认证成功后方可进入 `ready`）。
        let session_candidate = CoreSshTargetSession {
            ssh_device_id: req.ssh_device_id.clone(),
            generation: gen,
            host: req.host.clone(),
            port: req.port,
            username: req.username.clone(),
            auth_kind: req.auth_kind.clone(),
            secret: req.secret.clone(),
            known_host_line,
            host_key_fp: observed_fp.clone(),
            os_version: String::new(),
            arch: String::new(),
            phase: SshSessionPhase::Authenticating,
        };

        let probe_res = run_ssh_remote_command(
            &session_candidate,
            "uname -s && uname -m && uname -r",
            10,
        )
        .await;
        let (os_version, arch) = match probe_res {
            Ok((0, stdout, _)) => parse_uname_output(&stdout),
            Ok((_, _, stderr)) => {
                let code = classify_ssh_stderr(&stderr);
                return make_state(
                    ConnState::Offline,
                    SshSessionPhase::Failed,
                    String::new(),
                    String::new(),
                    observed_fp,
                    code.into(),
                );
            }
            Err(code) => {
                return make_state(
                    ConnState::Offline,
                    SshSessionPhase::Failed,
                    String::new(),
                    String::new(),
                    observed_fp,
                    code,
                );
            }
        };

        let mut ready_session = session_candidate;
        ready_session.os_version = os_version.clone();
        ready_session.arch = arch.clone();
        ready_session.phase = SshSessionPhase::Ready;

        self.sessions
            .write()
            .expect("core ssh relay lock")
            .insert(req.ssh_device_id.clone(), ready_session);

        make_state(
            ConnState::Online,
            SshSessionPhase::Ready,
            os_version,
            arch,
            observed_fp,
            String::new(),
        )
    }

    /// 处理 `ssh.disconnect` 并立即销毁目标会话与内存中凭据。
    pub fn handle_disconnect(&self, req: &SshDisconnectPayload) -> SshStatePayload {
        let mut map = self.sessions.write().expect("core ssh relay lock");
        let removed_gen = map
            .get(&req.ssh_device_id)
            .map(|s| s.generation)
            .unwrap_or(req.generation);
        if req.generation == 0 || removed_gen == req.generation {
            map.remove(&req.ssh_device_id);
        }
        SshStatePayload {
            ssh_device_id: req.ssh_device_id.clone(),
            attempt_id: String::new(),
            generation: removed_gen,
            state: ConnState::Offline,
            phase: SshSessionPhase::Closed.as_str().to_owned(),
            os_version: String::new(),
            arch: String::new(),
            host_key_fp: String::new(),
            error: String::new(),
        }
    }

    /// 执行经 Core 中转的远程 SSH MCP 工具调用（校验 `generation` 与审批标志，映射 Go `sshrunner/tools.go`）。
    pub async fn handle_mcp_call(&self, call: &SshMcpCallPayload) -> SshMcpResultPayload {
        let session = {
            let map = self.sessions.read().expect("core ssh relay lock");
            map.get(&call.target_device_id).cloned()
        };
        let Some(session) = session else {
            return ssh_err_result(call, 0, E_SSH_DISCONNECTED);
        };
        if call.generation > 0 && call.generation != session.generation {
            return ssh_err_result(call, session.generation, E_SSH_DISCONNECTED);
        }
        let Ok(Value::Object(args)) = serde_json::from_str::<Value>(call.arguments.get()) else {
            return ssh_err_result(call, session.generation, "E_TOOL_ARGUMENTS");
        };
        match execute_remote_ssh_tool(&session, &call.tool_name, &args, call.approved).await {
            Ok(data) => SshMcpResultPayload {
                call_id: call.call_id.clone(),
                target_device_id: call.target_device_id.clone(),
                task_id: call.task_id.clone(),
                generation: session.generation,
                data: to_raw_value(&data).ok(),
                error: String::new(),
            },
            Err(err) => ssh_err_result(call, session.generation, &err),
        }
    }

    /// 断线或退出时清理全部代理 SSH 目标会话。
    pub fn close_all(&self) {
        self.sessions.write().expect("core ssh relay lock").clear();
    }
}

/// 构造标准失败 `SshMcpResultPayload`。
fn ssh_err_result(call: &SshMcpCallPayload, gen: u64, err: &str) -> SshMcpResultPayload {
    SshMcpResultPayload {
        call_id: call.call_id.clone(),
        target_device_id: call.target_device_id.clone(),
        task_id: call.task_id.clone(),
        generation: gen,
        data: None,
        error: err.to_owned(),
    }
}

/// 通过 `ssh-keyscan` 采集远端主机公钥并计算标准 `SHA256:<base64>` 规范化指纹。
pub async fn scan_ssh_host_key(host: &str, port: u16) -> Result<(String, String), String> {
    let port_s = port.to_string();
    let mut cmd = Command::new("ssh-keyscan");
    cmd.args(["-T", "5", "-p", &port_s, host])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);

    let output = tokio::time::timeout(Duration::from_secs(7), cmd.output())
        .await
        .map_err(|_| E_SSH_KEEPALIVE_TIMEOUT.to_owned())?
        .map_err(|_| E_SSH_DISCONNECTED.to_owned())?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        if parts.len() >= 3 {
            if let Ok(key_blob) = base64::engine::general_purpose::STANDARD.decode(parts[2]) {
                let digest = Sha256::digest(&key_blob);
                let fp = format!(
                    "SHA256:{}",
                    base64::engine::general_purpose::STANDARD_NO_PAD.encode(digest)
                );
                return Ok((trimmed.to_owned(), normalize_host_key_fingerprint(&fp)));
            }
        }
    }
    Err(E_SSH_DISCONNECTED.into())
}

/// 通过隔离临时目录执行单次已认证且启用 `StrictHostKeyChecking=yes` + keepalive 的 SSH 远端命令。
pub async fn run_ssh_remote_command(
    session: &CoreSshTargetSession,
    remote_cmd: &str,
    timeout_sec: u64,
) -> Result<(i32, String, String), String> {
    let auth_dir = prepare_temp_ssh_auth(session)?;
    let port_s = session.port.to_string();
    let target = format!("{}@{}", session.username, session.host);
    let kh_opt = format!(
        "UserKnownHostsFile={}",
        auth_dir.known_hosts.to_string_lossy()
    );
    let control_path = std::env::temp_dir().join(format!("gh-ssh-control-{}", gh_protocol::sha256_hex(session.ssh_device_id.as_bytes())));

    let mut cmd = Command::new("ssh");
    cmd.args([
        "-p",
        &port_s,
        "-o",
        "StrictHostKeyChecking=yes",
        "-o",
        &kh_opt,
        "-o",
        "ConnectTimeout=8",
        "-o",
        "ServerAliveInterval=15",
        "-o",
        "ServerAliveCountMax=3",
        "-o",
        "LogLevel=ERROR",
        "-o",
        "ControlMaster=auto",
        "-o",
        "ControlPersist=60",
        "-o",
        &format!("ControlPath={}", control_path.to_string_lossy()),
    ]);

    if let Some(ref key_path) = auth_dir.key_file {
        cmd.args([
            "-o",
            "BatchMode=yes",
            "-o",
            "IdentitiesOnly=yes",
            "-i",
            &key_path.to_string_lossy(),
        ]);
    } else if let Some(ref askpass) = auth_dir.askpass_file {
        cmd.args([
            "-o",
            "BatchMode=no",
            "-o",
            "PreferredAuthentications=password,keyboard-interactive",
            "-o",
            "PubkeyAuthentication=no",
            "-o",
            "NumberOfPasswordPrompts=1",
        ]);
        cmd.env("SSH_ASKPASS", askpass);
        cmd.env("SSH_ASKPASS_REQUIRE", "force");
        cmd.env("DISPLAY", "ghosthand:0");
    }

    cmd.arg(&target)
        .arg("--")
        .arg(remote_cmd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);

    let out = tokio::time::timeout(Duration::from_secs(timeout_sec.clamp(2, 300)), cmd.output())
        .await
        .map_err(|_| E_SSH_KEEPALIVE_TIMEOUT.to_owned())?
        .map_err(|_| E_SSH_DISCONNECTED.to_owned())?;

    let stdout = String::from_utf8_lossy(&out.stdout[..out.stdout.len().min(MAX_SSH_OUTPUT_BYTES)])
        .into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr[..out.stderr.len().min(MAX_SSH_OUTPUT_BYTES)])
        .into_owned();
    Ok((out.status.code().unwrap_or(-1), stdout, stderr))
}

/// 在已认证 SSH 会话上执行远程工具调用（覆盖状态、文件、进程、命令行与脚本）。
pub async fn execute_remote_ssh_tool(
    session: &CoreSshTargetSession,
    tool_name: &str,
    args: &serde_json::Map<String, Value>,
    approved: bool,
) -> Result<Value, String> {
    match tool_name {
        TOOL_STATUS => {
            let (code, stdout, stderr) =
                run_ssh_remote_command(session, "uname -a && uptime", 10).await?;
            if code != 0 {
                return Err(format!("{E_SSH_REMOTE_FAILED}: {stderr}"));
            }
            Ok(json!({
                "platform": "linux",
                "os_version": session.os_version,
                "arch": session.arch,
                "host_key_fp": session.host_key_fp,
                "uptime": stdout.trim(),
                "status": "ready",
            }))
        }
        TOOL_FS_LIST => {
            let path = args
                .get("path")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty() && !s.contains('\0'))
                .ok_or("E_TOOL_ARGUMENTS")?;
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(200).clamp(1, 500);
            let cmd = format!("ls -la {} | head -n {}", shell_quote(path), limit + 1);
            let (code, stdout, stderr) = run_ssh_remote_command(session, &cmd, 15).await?;
            if code != 0 {
                return Err(format!("{E_SSH_REMOTE_FAILED}: {stderr}"));
            }
            Ok(json!({ "path": path, "output": stdout }))
        }
        TOOL_FS_READ => {
            let path = args
                .get("path")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty() && !s.contains('\0'))
                .ok_or("E_TOOL_ARGUMENTS")?;
            let offset = args.get("offset_line").and_then(Value::as_u64).unwrap_or(1).max(1);
            let max_lines = args.get("max_lines").and_then(Value::as_u64).unwrap_or(200).clamp(1, 1000);
            let end_line = offset + max_lines - 1;
            let cmd = format!("sed -n '{offset},{end_line}p' {}", shell_quote(path));
            let (code, stdout, stderr) = run_ssh_remote_command(session, &cmd, 15).await?;
            if code != 0 {
                return Err(format!("{E_SSH_REMOTE_FAILED}: {stderr}"));
            }
            Ok(json!({ "path": path, "offset_line": offset, "content": stdout }))
        }
        TOOL_FS_WRITE => {
            if !approved {
                return Err("E_APPROVAL_REQUIRED".into());
            }
            let path = args
                .get("path")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty() && !s.contains('\0'))
                .ok_or("E_TOOL_ARGUMENTS")?;
            let content = args.get("content").and_then(Value::as_str).ok_or("E_TOOL_ARGUMENTS")?;
            let append = args.get("append").and_then(Value::as_bool).unwrap_or(false)
                || args.get("mode").and_then(Value::as_str) == Some("append");
            let b64 = base64::engine::general_purpose::STANDARD.encode(content.as_bytes());
            let redir = if append { ">>" } else { ">" };
            let cmd = format!("printf '%s' {} | base64 -d {redir} {}", shell_quote(&b64), shell_quote(path));
            let (code, _, stderr) = run_ssh_remote_command(session, &cmd, 20).await?;
            if code != 0 {
                return Err(format!("{E_SSH_REMOTE_FAILED}: {stderr}"));
            }
            Ok(json!({ "path": path, "bytes_written": content.len(), "append": append }))
        }
        TOOL_PROCESSES => {
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(50).clamp(1, 300);
            let cmd = format!("ps -eo pid,ppid,user,%cpu,rss,stat,comm | head -n {}", limit + 1);
            let (code, stdout, stderr) = run_ssh_remote_command(session, &cmd, 15).await?;
            if code != 0 {
                return Err(format!("{E_SSH_REMOTE_FAILED}: {stderr}"));
            }
            Ok(json!({ "output": stdout }))
        }
        TOOL_PROCESS_MANAGE => {
            let action = args.get("action").and_then(Value::as_str).ok_or("E_TOOL_ARGUMENTS")?;
            if action != "service_status" && !approved {
                return Err("E_APPROVAL_REQUIRED".into());
            }
            let cmd = match action {
                "kill" | "terminate" => {
                    let pid = args.get("pid").and_then(Value::as_u64).filter(|p| *p > 1).ok_or("E_TOOL_ARGUMENTS")?;
                    format!("kill -TERM {pid}")
                }
                "kill_tree" => {
                    let pid = args.get("pid").and_then(Value::as_u64).filter(|p| *p > 1).ok_or("E_TOOL_ARGUMENTS")?;
                    format!("kill -TERM -{pid} || kill -KILL {pid}")
                }
                "service_status" | "service_start" | "service_stop" | "service_restart" | "start" | "stop" | "restart" => {
                    let name = args.get("name").and_then(Value::as_str).filter(|s| !s.trim().is_empty()).ok_or("E_TOOL_ARGUMENTS")?;
                    let sub = match action {
                        "service_status" => "is-active",
                        "service_start" | "start" => "start",
                        "service_stop" | "stop" => "stop",
                        _ => "restart",
                    };
                    format!("systemctl {sub} {}", shell_quote(name))
                }
                _ => return Err("E_TOOL_ARGUMENTS".into()),
            };
            let (code, stdout, stderr) = run_ssh_remote_command(session, &cmd, 20).await?;
            Ok(json!({ "action": action, "exit_code": code, "stdout": stdout, "stderr": stderr }))
        }
        TOOL_SHELL_EXEC => {
            if !approved {
                return Err("E_APPROVAL_REQUIRED".into());
            }
            let command = args.get("command").and_then(Value::as_str).filter(|s| !s.trim().is_empty()).ok_or("E_TOOL_ARGUMENTS")?;
            let timeout = args.get("timeout_sec").and_then(Value::as_u64).unwrap_or(30).clamp(1, 300);
            let cwd_prefix = args
                .get("cwd")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(|d| format!("cd {} && ", shell_quote(d)))
                .unwrap_or_default();
            let full = format!("{cwd_prefix}{command}");
            let (code, stdout, stderr) = run_ssh_remote_command(session, &full, timeout).await?;
            Ok(json!({ "exit_code": code, "stdout": stdout, "stderr": stderr }))
        }
        TOOL_SCRIPT_RUN => {
            if !approved {
                return Err("E_APPROVAL_REQUIRED".into());
            }
            let content = args
                .get("content")
                .or_else(|| args.get("script"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .ok_or("E_TOOL_ARGUMENTS")?;
            let timeout = args.get("timeout_sec").and_then(Value::as_u64).unwrap_or(30).clamp(1, 300);
            let interp = match args.get("interpreter").and_then(Value::as_str).unwrap_or("sh") {
                "sh" => "/bin/sh",
                "bash" => "/bin/bash",
                "ash" => "/bin/ash",
                "python" | "python3" => "python3",
                other => return Err(format!("interpreter_not_found: {other}")),
            };
            let b64 = base64::engine::general_purpose::STANDARD.encode(content.as_bytes());
            let full = format!("printf '%s' {} | base64 -d | {interp}", shell_quote(&b64));
            let (code, stdout, stderr) = run_ssh_remote_command(session, &full, timeout).await?;
            Ok(json!({ "exit_code": code, "stdout": stdout, "stderr": stderr }))
        }
        _ => Err("E_CAP_UNSUPPORTED".into()),
    }
}

/// 在隔离临时目录内构造 `known_hosts`、私钥或一次性 `SSH_ASKPASS` 辅助文件。
fn prepare_temp_ssh_auth(session: &CoreSshTargetSession) -> Result<TempSshAuthDir, String> {
    let dir = std::env::temp_dir().join(format!("gh-ssh-{}", gh_protocol::new_id()));
    fs::create_dir_all(&dir).map_err(|_| E_SSH_REMOTE_FAILED.to_owned())?;
    let known_hosts = dir.join("known_hosts");
    fs::write(&known_hosts, format!("{}\n", session.known_host_line))
        .map_err(|_| E_SSH_REMOTE_FAILED.to_owned())?;

    let (key_file, askpass_file) = if session.auth_kind == SSH_AUTH_PRIVATE_KEY {
        let kf = dir.join("id_key");
        fs::write(&kf, session.secret.as_bytes()).map_err(|_| E_SSH_PRIVATE_KEY_INVALID.to_owned())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&kf, fs::Permissions::from_mode(0o600));
        }
        (Some(kf), None)
    } else if session.auth_kind == SSH_AUTH_PASSWORD {
        let af = if cfg!(windows) {
            let p = dir.join("askpass.cmd");
            let secret_b64 = base64::engine::general_purpose::STANDARD.encode(session.secret.as_bytes());
            let script = format!(
                "@echo off\r\npowershell -NoProfile -Command \"[Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{secret_b64}'))\"\r\n"
            );
            fs::write(&p, script).map_err(|_| E_SSH_AUTH_FAILED.to_owned())?;
            p
        } else {
            let p = dir.join("askpass.sh");
            let secret_b64 = base64::engine::general_purpose::STANDARD.encode(session.secret.as_bytes());
            let script = format!("#!/bin/sh\nprintf '%s' '{secret_b64}' | base64 -d\n");
            fs::write(&p, script).map_err(|_| E_SSH_AUTH_FAILED.to_owned())?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&p, fs::Permissions::from_mode(0o700));
            }
            p
        };
        (None, Some(af))
    } else {
        return Err(E_SSH_AUTH_FAILED.into());
    };

    Ok(TempSshAuthDir {
        dir,
        known_hosts,
        key_file,
        askpass_file,
    })
}

/// 校验 PEM / OpenSSH 私钥头尾格式，格式错误时立即拒绝而不发起无效网络握手。
pub fn looks_like_private_key(secret: &str) -> bool {
    let s = secret.trim();
    s.contains("-----BEGIN ") && s.contains("PRIVATE KEY-----") && s.contains("-----END ")
}

/// 将 `uname -s/-m/-r` 输出解析为 `(os_version, arch)`。
fn parse_uname_output(stdout: &str) -> (String, String) {
    let mut lines = stdout.lines().map(str::trim).filter(|l| !l.is_empty());
    let sys = lines.next().unwrap_or("Linux");
    let mach = lines.next().unwrap_or("amd64");
    let rel = lines.next().unwrap_or("");
    let arch = match mach {
        "x86_64" => "amd64",
        "aarch64" | "arm64" => "arm64",
        other => other,
    };
    let os_ver = if rel.is_empty() {
        format!("{sys} (SSH)")
    } else {
        format!("{sys} {rel}")
    };
    (os_ver, arch.to_owned())
}

/// 将 OpenSSH stderr 错误映射为稳定 SSH 错误码（绝不透传原始凭据）。
fn classify_ssh_stderr(stderr: &str) -> &'static str {
    let low = stderr.to_ascii_lowercase();
    if low.contains("host key verification failed") || low.contains("remote host identification has changed") {
        E_SSH_HOST_KEY_MISMATCH
    } else if low.contains("permission denied") || low.contains("authentication failed") {
        E_SSH_AUTH_FAILED
    } else if low.contains("invalid format") || low.contains("bad permissions") {
        E_SSH_PRIVATE_KEY_INVALID
    } else if low.contains("timed out") || low.contains("broken pipe") {
        E_SSH_KEEPALIVE_TIMEOUT
    } else {
        E_SSH_DISCONNECTED
    }
}

/// POSIX 单引号安全转义，防止远端 Shell 注入。
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}
