//! Core 侧 SSH Agent 代理中转与远程工具执行器：完成真实 HostKey 校验、认证、持久多路复用会话、
//! `uname` 探测、远程 MCP 工具与连接代隔离（对齐 Doc 08 第 3 节）。
//!
//! 每条目标会话都建立一次真实的 `ControlMaster` 长连接，命令、PTY 终端与远程工具全部通过
//! `ControlPath` 复用同一条已认证连接，不再为每次调用新建 `ssh` 子进程。

use std::fs;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::Ordering;
use std::sync::Arc;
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
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;
#[cfg(windows)]
use std::os::windows::process::CommandExt;

use crate::integrations::ssh_relay_models::{
    channel_alive, CoreSshRelayManager, CoreSshTargetSession, PersistentSshChannel,
};

/// 单次远程 SSH 命令输出字节上限（64 KiB）。
const MAX_SSH_OUTPUT_BYTES: usize = 64 << 10;
const MAX_SSH_TERMINAL_SESSIONS: usize = 16;

/// 临时凭据与 `known_hosts` 隔离目录守卫，离开作用域自动彻底擦除敏感文件。
pub(crate) struct TempSshAuthDir {
    pub(crate) dir: PathBuf,
    pub(crate) known_hosts: PathBuf,
    pub(crate) key_file: Option<PathBuf>,
    pub(crate) askpass_file: Option<PathBuf>,
    /// 持久主连接的 `ControlPath` socket。
    pub(crate) control_path: PathBuf,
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

    /// 将指定目标的旧代 PTY 终端与多路复用通道一并回收。
    async fn retire_target(&self, ssh_device_id: &str) {
        self.retire_target_terminals(ssh_device_id, None).await;
        self.drop_channel(ssh_device_id).await;
    }

    /// 回收指定目标名下不属于 `keep_generation` 的终端句柄。
    ///
    /// `keep_generation` 为 `None` 时回收该目标的全部终端。
    async fn retire_target_terminals(&self, ssh_device_id: &str, keep_generation: Option<u64>) {
        let handles = {
            let mut terminals = self.terminals.write().expect("ssh terminal lock");
            let session_ids: Vec<String> = terminals
                .iter()
                .filter(|(_, handle)| {
                    handle.target_device_id == ssh_device_id
                        && keep_generation
                            .map(|generation| handle.ssh_generation != Some(generation))
                            .unwrap_or(true)
                })
                .map(|(session_id, _)| session_id.clone())
                .collect();
            session_ids
                .into_iter()
                .filter_map(|session_id| terminals.remove(&session_id))
                .collect::<Vec<_>>()
        };
        cleanup_terminal_handles(handles).await;
    }

    /// 把新通道登记为目标的当前代通道；仅当被替换的是另一条通道时才关闭旧通道。
    async fn install_channel(&self, ssh_device_id: &str, channel: &Arc<PersistentSshChannel>) {
        let previous = self
            .multiplex
            .write()
            .expect("core ssh multiplex lock")
            .insert(ssh_device_id.to_owned(), Arc::clone(channel));
        if let Some(previous) = previous {
            if !Arc::ptr_eq(&previous, channel) {
                previous.shutdown().await;
            }
        }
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

        if !valid_ssh_host(&req.host)
            || req.port == 0
            || !valid_ssh_username(&req.username)
        {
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
        let fingerprint_key = format!(
            "{}:{}:{}:{}",
            req.host, req.port, req.username, req.auth_kind
        );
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
            fingerprint_key,
        };

        // 建立（或复用）持久 ControlMaster 长连接：只在这里完成一次真实认证，
        // 后续命令、远程工具与 PTY 终端全部通过同一条已认证连接复用。
        let channel = match self.ensure_channel(&session_candidate).await {
            Ok(channel) => channel,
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

        let probe_res =
            run_channel_command(&channel, "uname -s && uname -m && uname -r", 10).await;
        let (os_version, arch) = match probe_res {
            Ok((0, stdout, _)) => parse_uname_output(&stdout),
            Ok((_, _, stderr)) => {
                let code = classify_ssh_stderr(&stderr);
                self.drop_channel(&req.ssh_device_id).await;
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
                self.drop_channel(&req.ssh_device_id).await;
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

        // 同目标的旧代终端必须先彻底关闭，避免旧代请求命中新连接；通道本身可能是
        // `ensure_channel` 刚复用成功的同一条连接，因此只按代回收终端。
        self.retire_target_terminals(&req.ssh_device_id, Some(gen))
            .await;
        self.install_channel(&req.ssh_device_id, &channel).await;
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

    /// 处理 `ssh.disconnect` 并立即销毁目标会话、持久连接与内存中凭据。
    pub async fn handle_disconnect(&self, req: &SshDisconnectPayload) -> SshStatePayload {
        let mut map = self.sessions.write().expect("core ssh relay lock");
        let removed_gen = map
            .get(&req.ssh_device_id)
            .map(|s| s.generation)
            .unwrap_or(req.generation);
        if req.generation == 0 || removed_gen == req.generation {
            map.remove(&req.ssh_device_id);
            drop(map);
            let handles = {
                let mut terminals = self.terminals.write().expect("ssh terminal lock");
                let session_ids: Vec<String> = terminals
                    .iter()
                    .filter(|(_, handle)| {
                        handle.target_device_id == req.ssh_device_id
                            && (req.generation == 0
                                || handle.ssh_generation == Some(removed_gen))
                    })
                    .map(|(session_id, _)| session_id.clone())
                    .collect();
                session_ids
                    .into_iter()
                    .filter_map(|session_id| terminals.remove(&session_id))
                    .collect::<Vec<_>>()
            };
            cleanup_terminal_handles(handles).await;
            self.drop_channel(&req.ssh_device_id).await;
        } else {
            drop(map);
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
        let Some(channel) = self.channel_for(&call.target_device_id, session.generation) else {
            return ssh_err_result(call, session.generation, E_SSH_DISCONNECTED);
        };
        // 失效的 ControlMaster 不允许继续服务请求：立即回收通道并返回断线错误，
        // 由控制端重新发起 `ssh.connect` 建立新代连接，绝不静默重试旧代调用。
        if channel.master_exited() || !channel.control_socket_ready() {
            self.drop_channel(&call.target_device_id).await;
            return ssh_err_result(call, session.generation, E_SSH_DISCONNECTED);
        }
        channel.touch().await;
        match execute_remote_ssh_tool(&channel, &session, &call.tool_name, &args, call.approved)
            .await
        {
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
        let handles = self
            .terminals
            .write()
            .expect("ssh terminal lock")
            .drain()
            .map(|(_, handle)| handle)
            .collect::<Vec<_>>();
        if !handles.is_empty() {
            tokio::spawn(async move {
                cleanup_terminal_handles(handles).await;
            });
        }
        let drained: Vec<Arc<PersistentSshChannel>> = self
            .multiplex
            .write()
            .expect("core ssh multiplex lock")
            .drain()
            .map(|(_, channel)| channel)
            .collect();
        if !drained.is_empty() {
            tokio::spawn(async move {
                for channel in drained {
                    channel.shutdown().await;
                }
            });
        }
    }

    /// 返回指定目标当前代的持久复用通道（旧代请求一律拒绝）。
    pub(crate) fn channel_for(
        &self,
        ssh_device_id: &str,
        generation: u64,
    ) -> Option<Arc<PersistentSshChannel>> {
        self.multiplex
            .read()
            .expect("core ssh multiplex lock")
            .get(ssh_device_id)
            .filter(|channel| channel.generation == generation)
            .cloned()
    }

    /// 建立或复用目标的持久 ControlMaster 通道，并等待其真正可复用。
    async fn ensure_channel(
        &self,
        session: &CoreSshTargetSession,
    ) -> Result<Arc<PersistentSshChannel>, String> {
        if let Some(existing) = self.channel_for(&session.ssh_device_id, session.generation) {
            if existing.fingerprint_key == session.fingerprint_key && channel_alive(&existing) {
                existing.touch().await;
                return Ok(existing);
            }
            self.retire_target(&session.ssh_device_id).await;
        } else if self
            .multiplex
            .read()
            .expect("core ssh multiplex lock")
            .contains_key(&session.ssh_device_id)
        {
            // A channel from an older generation is still registered for this
            // target. Retire it (and its terminals) before building the new
            // generation so no stale master keeps running in the background.
            self.retire_target(&session.ssh_device_id).await;
        }
        let auth_dir = prepare_temp_ssh_auth(session)?;
        let control_path = auth_dir.control_path.clone();
        let channel = Arc::new(PersistentSshChannel {
            generation: session.generation,
            fingerprint_key: session.fingerprint_key.clone(),
            master: tokio::sync::Mutex::new(None),
            control_path: control_path.clone(),
            auth_dir: tokio::sync::Mutex::new(Some(auth_dir)),
            last_used: tokio::sync::Mutex::new(std::time::Instant::now()),
            username: session.username.clone(),
            host: session.host.clone(),
            port: session.port,
            secret: session.secret.clone(),
        });
        let master = start_control_master(session, &channel).await?;
        *channel.master.lock().await = Some(master);

        // 轮询 `ControlPath` socket 出现即代表主连接已完成认证并进入多路复用状态。
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while std::time::Instant::now() < deadline {
            if channel.control_socket_ready() {
                channel.touch().await;
                Self::spawn_keepalive(
                    Arc::clone(&channel),
                    session.ssh_device_id.clone(),
                    session.generation,
                );
                return Ok(channel);
            }
            if channel.master_exited() {
                channel.shutdown().await;
                return Err(E_SSH_AUTH_FAILED.to_owned());
            }
            tokio::time::sleep(Duration::from_millis(120)).await;
        }
        channel.shutdown().await;
        Err(E_SSH_KEEPALIVE_TIMEOUT.to_owned())
    }

    /// 启动持久主连接的 keepalive 巡检：定期探测复用通道，失效时关闭主连接并记录原因。
    ///
    /// 断线后下一次 `ssh.connect`（同代或新代）会重新建立真实认证连接；巡检本身绝不
    /// 伪造 `ready` 状态，只负责回收已失效的通道与临时凭据。
    fn spawn_keepalive(channel: Arc<PersistentSshChannel>, target: String, generation: u64) {
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(15)).await;
                if Arc::strong_count(&channel) <= 1 {
                    // 管理器已丢弃该通道，巡检自然结束。
                    break;
                }
                if channel.master_exited() || !channel.control_socket_ready() {
                    tracing::warn!(
                        target = %target,
                        generation,
                        "ssh control master is no longer reusable; recycling channel"
                    );
                    channel.shutdown().await;
                    break;
                }
                match run_channel_command(&channel, "true", 8).await {
                    Ok((0, _, _)) => channel.touch().await,
                    Ok((_, _, stderr)) => {
                        tracing::warn!(
                            target = %target,
                            error = %classify_ssh_stderr(&stderr),
                            "ssh keepalive probe failed; recycling channel"
                        );
                        channel.shutdown().await;
                        break;
                    }
                    Err(code) => {
                        tracing::warn!(
                            target = %target,
                            error = %code,
                            "ssh keepalive probe errored; recycling channel"
                        );
                        channel.shutdown().await;
                        break;
                    }
                }
            }
        });
    }

    /// 关闭并移除指定目标的持久通道。
    pub(crate) async fn drop_channel(&self, ssh_device_id: &str) {
        let removed = self
            .multiplex
            .write()
            .expect("core ssh multiplex lock")
            .remove(ssh_device_id);
        if let Some(channel) = removed {
            channel.shutdown().await;
        }
    }

    /// 在指定 SSH 会话上打开真实远端 PTY，并把输出转发为 `terminal.output` 帧。
    ///
    /// 本地 `ssh -tt` 客户端自身运行在真实伪终端上（Windows ConPTY / Unix openpty），
    /// 因此 `terminal.resize` 会由 OpenSSH 转换为标准 RFC 4254 `window-change` 请求发给远端，
    /// 而不是只更新本地元数据。
    pub async fn open_terminal(
        &self,
        frame: &gh_protocol::TerminalFrame,
        outbound: Arc<crate::transport::queue::PriorityOutboundQueue>,
    ) -> Result<(), String> {
        let target = frame.target_device_id.trim();
        if target.is_empty() {
            return Err("E_SSH_DISCONNECTED".into());
        }
        let session = {
            let map = self.sessions.read().expect("core ssh relay lock");
            map.get(target).cloned()
        }
        .ok_or_else(|| E_SSH_DISCONNECTED.to_owned())?;
        if frame.generation > 0 && frame.generation != session.generation {
            return Err(E_SSH_DISCONNECTED.into());
        }
        let channel = self
            .channel_for(target, session.generation)
            .ok_or_else(|| E_SSH_DISCONNECTED.to_owned())?;
        let session_id = frame.session_id.trim();
        if session_id.is_empty() {
            return Err("E_TERMINAL_INVALID_SESSION".into());
        }
        {
            let guard = self.terminals.read().expect("ssh terminal lock");
            if let Some(existing) = guard.get(session_id) {
                if existing.target_device_id == target
                    && existing.ssh_generation == Some(session.generation)
                {
                    return Ok(());
                }
                return Err("E_TERMINAL_INVALID_SESSION".into());
            }
            if guard.len() >= MAX_SSH_TERMINAL_SESSIONS {
                return Err("E_TERMINAL_LIMIT".into());
            }
        }
        let (cols, rows) = gh_protocol::clamp_terminal_dimensions(
            if frame.cols > 0 { frame.cols } else { 120 },
            if frame.rows > 0 { frame.rows } else { 32 },
        );
        let (cols, rows) = (cols as u16, rows as u16);
        let remote = match frame.shell.unwrap_or(gh_protocol::TerminalShell::Sh) {
            gh_protocol::TerminalShell::Powershell => "exec pwsh -i".to_owned(),
            _ => format!(
                "exec /bin/sh -c {}",
                shell_quote(crate::integrations::terminal_pty::INTERACTIVE_UNIX_SHELL)
            ),
        };
        let cmd = {
            let auth_dir_guard = channel.auth_dir.lock().await;
            let Some(auth_dir) = auth_dir_guard.as_ref() else {
                return Err(E_SSH_DISCONNECTED.into());
            };
            build_ssh_terminal_command(&channel, auth_dir, &remote)
        };
        let crate::integrations::terminal_pty::PtySpawn {
            io,
            mut child,
            used_pty,
        } = crate::integrations::terminal_pty::spawn_command_with_pty(cmd, cols, rows)
            .map_err(|_| "E_TERMINAL_START_FAILED".to_owned())?;
        let pid = child.id();
        let (stdout, stderr, mut stdin, pty) = match io {
            crate::integrations::terminal_pty::TerminalIo::Pty {
                reader,
                writer,
                control,
            } => (reader, None, writer, Some(control)),
            crate::integrations::terminal_pty::TerminalIo::Pipes {
                stdin,
                stdout,
                stderr,
            } => (
                Box::new(stdout) as Box<dyn tokio::io::AsyncRead + Unpin + Send>,
                Some(Box::new(stderr) as Box<dyn tokio::io::AsyncRead + Unpin + Send>),
                Box::new(stdin) as Box<dyn tokio::io::AsyncWrite + Unpin + Send>,
                None,
            ),
        };
        if !used_pty {
            tracing::warn!(
                session = %session_id,
                "ssh terminal fell back to pipes; remote window-change resizes are unavailable"
            );
        }
        let child = std::sync::Arc::new(tokio::sync::Mutex::new(child));
        let (input_tx, mut input_rx) = mpsc::channel::<Vec<u8>>(64);
        let (kill_tx, mut kill_rx) = tokio::sync::oneshot::channel::<()>();
        let session_key = session_id.to_owned();
        let output_target = target.to_owned();
        let output_generation = session.generation;
        self.terminals.write().expect("ssh terminal lock").insert(
            session_key.clone(),
            crate::integrations::terminal_models::ActiveTerminalHandle {
                meta: crate::integrations::terminal_models::TerminalSessionMeta {
                    session_id: session_key.clone(),
                    cols,
                    rows,
                },
                stdin_tx: Some(input_tx),
                kill_tx: Some(kill_tx),
                pid,
                pty,
                ssh_generation: Some(session.generation),
                target_device_id: output_target.clone(),
                ssh_channel: Some(Arc::clone(&channel)),
                ssh_child: Some(std::sync::Arc::clone(&child)),
            },
        );
        channel.touch().await;
        tokio::spawn(async move {
            while let Some(bytes) = input_rx.recv().await {
                if stdin.write_all(&bytes).await.is_err() {
                    break;
                }
                let _ = stdin.flush().await;
            }
        });
        crate::integrations::terminal::spawn_stream_forwarder_for(
            session_key.clone(),
            output_target.clone(),
            output_generation,
            stdout,
            Arc::clone(&outbound),
        );
        if let Some(stderr) = stderr {
            crate::integrations::terminal::spawn_stream_forwarder_for(
                session_key.clone(),
                output_target.clone(),
                output_generation,
                stderr,
                Arc::clone(&outbound),
            );
        }
        let mgr_terminals = self.terminals.clone();
        let exit_outbound = Arc::clone(&outbound);
        let exit_session = session_key.clone();
        let exit_target = output_target.clone();
        let exit_generation = output_generation;
        tokio::spawn(async move {
            let mut child = child.lock().await;
            let exit_code = tokio::select! {
                _ = &mut kill_rx => {
                    child.kill().await;
                    child.wait().await
                }
                status = child.wait() => status,
            };
            mgr_terminals.write().expect("ssh terminal lock").remove(&exit_session);
            crate::integrations::send_terminal_exit_for(
                &exit_outbound,
                &exit_session,
                &exit_target,
                exit_generation,
                exit_code,
                "",
            )
            .await;
        });
        Ok(())
    }

    /// 向已绑定的 SSH 终端写入输入，并校验目标与连接代。
    pub async fn write_terminal_input(&self, frame: &gh_protocol::TerminalFrame) -> Result<(), String> {
        let target = frame.target_device_id.trim();
        let sender = {
            let guard = self.terminals.read().expect("ssh terminal lock");
            let handle = guard
                .get(&frame.session_id)
                .ok_or_else(|| "E_TERMINAL_NOT_FOUND".to_owned())?;
            if handle.target_device_id != target
                || frame.generation > 0 && handle.ssh_generation != Some(frame.generation)
            {
                return Err(E_SSH_DISCONNECTED.into());
            }
            handle
                .stdin_tx
                .clone()
                .ok_or_else(|| "E_TERMINAL_NOT_FOUND".to_owned())?
        };
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&frame.data)
            .unwrap_or_else(|_| frame.data.as_bytes().to_vec());
        sender.send(bytes).await.map_err(|_| "E_TERMINAL_CLOSED".to_owned())
    }

    /// 对真实远端 PTY 发送窗口尺寸变化（OpenSSH `window-change`）。
    ///
    /// 本地 `ssh` 客户端运行在真实伪终端上，`TIOCSWINSZ` / `ResizePseudoConsole`
    /// 会被 OpenSSH 转换为发往远端的 RFC 4254 窗口变更请求。
    pub async fn resize_terminal(
        &self,
        frame: &gh_protocol::TerminalFrame,
        cols: u16,
        rows: u16,
    ) {
        let target = frame.target_device_id.trim();
        let channel = {
            let mut guard = self.terminals.write().expect("ssh terminal lock");
            let Some(handle) = guard.get_mut(&frame.session_id) else {
                return;
            };
            if handle.target_device_id != target
                || frame.generation > 0 && handle.ssh_generation != Some(frame.generation)
            {
                return;
            }
            handle.meta.cols = cols;
            handle.meta.rows = rows;
            if let Some(pty) = handle.pty.as_ref() {
                if let Err(err) = pty.resize(cols, rows) {
                    tracing::warn!(
                        session = %frame.session_id,
                        error = %err,
                        "ssh terminal resize rejected by local pty backend"
                    );
                }
            }
            handle.ssh_channel.clone()
        };
        if let Some(channel) = channel {
            channel.touch().await;
        }
    }

    /// 关闭指定远端 SSH 终端并终止远端 Shell 子进程。
    pub async fn close_terminal(&self, frame: &gh_protocol::TerminalFrame) {
        let target = frame.target_device_id.trim();
        let handle = {
            let mut guard = self.terminals.write().expect("ssh terminal lock");
            if guard
                .get(&frame.session_id)
                .is_some_and(|handle| {
                    handle.target_device_id == target
                        && (frame.generation == 0
                            || handle.ssh_generation == Some(frame.generation))
                })
            {
                guard.remove(&frame.session_id)
            } else {
                None
            }
        };
        if let Some(mut handle) = handle {
            if let Some(kill) = handle.kill_tx.take() {
                let _ = kill.send(());
            }
            // 先终止本地 `ssh` 客户端进程树（PTY 场景下它是会话首进程），
            // 再兜底 kill 句柄，避免远端 Shell 与端口转发残留。
            if let Some(pid) = handle.pid {
                crate::integrations::terminal::terminate_terminal_tree(pid).await;
            }
            if let Some(child) = handle.ssh_child.as_ref() {
                if let Ok(mut child) = child.try_lock() {
                    child.kill().await;
                    let _ = child.wait().await;
                }
            }
        }
    }
}

/// 拒绝会被 OpenSSH 解释为选项或包含控制字符的目标主机名。
fn valid_ssh_host(host: &str) -> bool {
    let host = host.trim();
    !host.is_empty()
        && !host.starts_with('-')
        && !host
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control() || ch == '@')
}

/// 拒绝会被拼接为选项或破坏 `user@host` 目标的用户名。
fn valid_ssh_username(username: &str) -> bool {
    let username = username.trim();
    !username.is_empty()
        && !username.starts_with('-')
        && !username
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control() || ch == '@')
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

/// 启动 `ControlMaster` 主连接进程（`ssh -N -M`），只完成一次真实认证与 keepalive。
async fn start_control_master(
    session: &CoreSshTargetSession,
    channel: &PersistentSshChannel,
) -> Result<tokio::process::Child, String> {
    let auth_dir_guard = channel.auth_dir.lock().await;
    let Some(auth_dir) = auth_dir_guard.as_ref() else {
        return Err(E_SSH_DISCONNECTED.to_owned());
    };
    let mut cmd = build_ssh_command(session, auth_dir, &channel.control_path, true);
    let target = format!("{}@{}", session.username, session.host);
    cmd.arg("-N")
        .arg(target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        // Authentication diagnostics are intentionally discarded; keeping an
        // unread pipe can deadlock a long-running master once it fills.
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    cmd.spawn().map_err(|_| E_SSH_DISCONNECTED.to_owned())
}

/// 组装统一的主机指纹校验、认证与多路复用参数。
fn build_ssh_command(
    session: &CoreSshTargetSession,
    auth_dir: &TempSshAuthDir,
    control_path: &std::path::Path,
    master: bool,
) -> Command {
    let port_s = session.port.to_string();
    let kh_opt = format!(
        "UserKnownHostsFile={}",
        auth_dir.known_hosts.to_string_lossy()
    );
    let mut cmd = Command::new("ssh");
    let master_opt = if master {
        "ControlMaster=yes"
    } else {
        "ControlMaster=no"
    };
    let control_opt = format!("ControlPath={}", control_path.to_string_lossy());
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
        master_opt,
        "-o",
        "ControlPersist=300",
        "-o",
        &control_opt,
    ]);

    if let Some(ref key_path) = auth_dir.key_file {
        let key_str = key_path.to_string_lossy().into_owned();
        cmd.args([
            "-o",
            "BatchMode=yes",
            "-o",
            "IdentitiesOnly=yes",
            "-i",
            &key_str,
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
        cmd.env("GH_SSH_ASKPASS_SECRET", &session.secret);
        cmd.env("SSH_ASKPASS_REQUIRE", "force");
        cmd.env("DISPLAY", "ghosthand:0");
    }
    cmd
}

/// 构造在本地伪终端上运行的交互式 `ssh -tt` 客户端命令。`-tt` 强制为远端分配 PTY，
/// 本地 PTY 尺寸变化会被 OpenSSH 转成 RFC 4254 `window-change` 消息。
fn build_ssh_terminal_command(
    channel: &PersistentSshChannel,
    auth_dir: &TempSshAuthDir,
    remote: &str,
) -> std::process::Command {
    let kh_opt = format!(
        "UserKnownHostsFile={}",
        auth_dir.known_hosts.to_string_lossy()
    );
    let port_s = channel.port.to_string();
    let control_opt = format!("ControlPath={}", channel.control_path.to_string_lossy());
    let mut cmd = std::process::Command::new("ssh");
    cmd.args([
        "-tt",
        "-p",
        &port_s,
        "-o",
        "StrictHostKeyChecking=yes",
        "-o",
        &kh_opt,
        "-o",
        "ConnectTimeout=8",
        "-o",
        "LogLevel=ERROR",
        "-o",
        "ControlMaster=no",
        "-o",
        &control_opt,
    ]);
    if let Some(ref key_path) = auth_dir.key_file {
        let key_str = key_path.to_string_lossy().into_owned();
        cmd.args([
            "-o",
            "BatchMode=yes",
            "-o",
            "IdentitiesOnly=yes",
            "-i",
            &key_str,
        ]);
    } else if let Some(ref askpass) = auth_dir.askpass_file {
        cmd.args([
            "-o", "BatchMode=no",
            "-o", "PreferredAuthentications=password,keyboard-interactive",
            "-o", "PubkeyAuthentication=no",
            "-o", "NumberOfPasswordPrompts=1",
        ]);
        cmd.env("SSH_ASKPASS", askpass);
        cmd.env("GH_SSH_ASKPASS_SECRET", &channel.secret);
        cmd.env("SSH_ASKPASS_REQUIRE", "force");
        cmd.env("DISPLAY", "ghosthand:0");
    }
    let target_arg = format!("{}@{}", channel.username, channel.host);
    cmd.arg(target_arg).arg(remote);
    // `TERM` must be set before the client requests the remote PTY; without it
    // OpenSSH reports "TERM environment variable not set" and interactive
    // programs lose their terminfo capabilities.
    cmd.env("TERM", "xterm-256color");
    cmd
}

/// 通过已认证的持久多路复用通道执行单次远端命令。
pub async fn run_channel_command(
    channel: &PersistentSshChannel,
    remote_cmd: &str,
    timeout_sec: u64,
) -> Result<(i32, String, String), String> {
    let auth_dir_guard = channel.auth_dir.lock().await;
    let Some(auth_dir) = auth_dir_guard.as_ref() else {
        return Err(E_SSH_DISCONNECTED.to_owned());
    };
    let mut cmd = Command::new("ssh");
    let kh_opt = format!(
        "UserKnownHostsFile={}",
        auth_dir.known_hosts.to_string_lossy()
    );
    let port_s = channel.port.to_string();
    let control_opt = format!("ControlPath={}", channel.control_path.to_string_lossy());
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
        "LogLevel=ERROR",
        "-o",
        "ControlMaster=no",
        "-o",
        &control_opt,
    ]);
    if let Some(ref key_path) = auth_dir.key_file {
        let key_str = key_path.to_string_lossy().into_owned();
        cmd.args([
            "-o",
            "BatchMode=yes",
            "-o",
            "IdentitiesOnly=yes",
            "-i",
            &key_str,
        ]);
    }
    // Target user/host are carried by the control socket; OpenSSH still validates them.
    let target = format!("{}@{}", channel.username, channel.host);
    cmd.arg(target)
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
    channel: &PersistentSshChannel,
    session: &CoreSshTargetSession,
    tool_name: &str,
    args: &serde_json::Map<String, Value>,
    approved: bool,
) -> Result<Value, String> {
    match tool_name {
        TOOL_STATUS => {
            let (code, stdout, stderr) =
                run_channel_command(channel, "uname -a && uptime", 10).await?;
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
            let (code, stdout, stderr) = run_channel_command(channel, &cmd, 15).await?;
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
            let (code, stdout, stderr) = run_channel_command(channel, &cmd, 15).await?;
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
            let (code, _, stderr) = run_channel_command(channel, &cmd, 20).await?;
            if code != 0 {
                return Err(format!("{E_SSH_REMOTE_FAILED}: {stderr}"));
            }
            Ok(json!({ "path": path, "bytes_written": content.len(), "append": append }))
        }
        TOOL_PROCESSES => {
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(50).clamp(1, 300);
            let cmd = format!("ps -eo pid,ppid,user,%cpu,rss,stat,comm | head -n {}", limit + 1);
            let (code, stdout, stderr) = run_channel_command(channel, &cmd, 15).await?;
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
            let (code, stdout, stderr) = run_channel_command(channel, &cmd, 20).await?;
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
            let (code, stdout, stderr) = run_channel_command(channel, &full, timeout).await?;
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
            let (code, stdout, stderr) = run_channel_command(channel, &full, timeout).await?;
            Ok(json!({ "exit_code": code, "stdout": stdout, "stderr": stderr }))
        }
        _ => Err("E_CAP_UNSUPPORTED".into()),
    }
}

/// 终止并回收指定 SSH 目标名下的终端进程、PTY 与本地 `ssh` 客户端。
async fn cleanup_terminal_handles(
    handles: Vec<crate::integrations::terminal_models::ActiveTerminalHandle>,
) {
    for mut handle in handles {
        if let Some(kill_tx) = handle.kill_tx.take() {
            let _ = kill_tx.send(());
        }
        if let Some(pid) = handle.pid {
            crate::integrations::terminal::terminate_terminal_tree(pid).await;
        }
        if let Some(child) = handle.ssh_child.take() {
            let mut child = child.lock().await;
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
    }
}

/// 在隔离临时目录内构造 `known_hosts`、私钥或一次性 `SSH_ASKPASS` 辅助文件。
fn prepare_temp_ssh_auth(session: &CoreSshTargetSession) -> Result<TempSshAuthDir, String> {
    let dir = std::env::temp_dir().join(format!("gh-ssh-{}", gh_protocol::new_id()));
    fs::create_dir_all(&dir).map_err(|_| E_SSH_REMOTE_FAILED.to_owned())?;
    #[cfg(windows)]
    secure_windows_file(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))
            .map_err(|_| E_SSH_REMOTE_FAILED.to_owned())?;
    }
    let known_hosts = dir.join("known_hosts");
    fs::write(&known_hosts, format!("{}\n", session.known_host_line))
        .map_err(|_| E_SSH_REMOTE_FAILED.to_owned())?;
    #[cfg(windows)]
    secure_windows_file(&known_hosts)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&known_hosts, fs::Permissions::from_mode(0o600))
            .map_err(|_| E_SSH_REMOTE_FAILED.to_owned())?;
    }
    // A short `ControlPath` keeps the socket under the Unix 104-byte `sun_path` limit while still
    // being unique per target generation.
    let control_token = gh_protocol::sha256_hex(
        format!("{}:{}", session.ssh_device_id, session.generation).as_bytes(),
    );
    let control_path = dir.join(format!("cm-{}", &control_token[..16]));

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
            let script = "@echo off\r\npowershell -NoProfile -Command \"[Environment]::GetEnvironmentVariable('GH_SSH_ASKPASS_SECRET')\"\r\n";
            fs::write(&p, script).map_err(|_| E_SSH_AUTH_FAILED.to_owned())?;
            #[cfg(windows)]
            secure_windows_file(&p)?;
            p
        } else {
            let p = dir.join("askpass.sh");
            let script = "#!/bin/sh\nprintf '%s' \"$GH_SSH_ASKPASS_SECRET\"\n";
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
        control_path,
    })
}

#[cfg(windows)]
fn secure_windows_file(path: &std::path::Path) -> Result<(), String> {
    // Restrict the credential helper to the current identity. The process runs
    // under the service account, so inheritable ACLs must be removed explicitly.
    let path_text = path.to_string_lossy().into_owned();
    let account = std::env::var("USERNAME").unwrap_or_else(|_| "SYSTEM".to_owned());
    let grant = format!("{account}:R");
    let status = std::process::Command::new("icacls")
        .args([
            path_text.as_str(),
            "/inheritance:r",
            "/grant:r",
            grant.as_str(),
        ])
        .status()
        .map_err(|_| E_SSH_AUTH_FAILED.to_owned())?;
    if status.success() { Ok(()) } else { Err(E_SSH_AUTH_FAILED.to_owned()) }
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
