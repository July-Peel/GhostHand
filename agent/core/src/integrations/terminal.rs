//! 交互式终端会话生命周期与真实 PTY（Windows ConPTY / Unix openpty）桥接实现：确保关闭或断线时
//! 彻底回收子进程、伪终端与句柄（对齐 H02.4）。

use std::sync::Arc;

use base64::Engine as _;
use gh_protocol::{
    clamp_terminal_dimensions, Envelope, MessageType, TerminalFrame, MAX_TERMINAL_SESSIONS,
    TERMINAL_CHUNK_SIZE,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};

use crate::integrations::terminal_models::{
    ActiveTerminalHandle, TerminalManager, TerminalSessionMeta,
};
use crate::integrations::terminal_pty::{spawn_with_pty, PtySpawn, TerminalIo};
use crate::transport::queue::PriorityOutboundQueue;

impl TerminalManager {
    /// 登记一个轻量级终端元数据条目（供单元测试或非流式占位调用）。
    pub fn open(&self, session_id: impl Into<String>, cols: u16, rows: u16) {
        let id = session_id.into();
        let (cols, rows) = clamp_terminal_dimensions(cols as i32, rows as i32);
        self.sessions.write().expect("terminal lock").insert(
            id.clone(),
            ActiveTerminalHandle {
                meta: TerminalSessionMeta {
                    session_id: id,
                    cols: cols as u16,
                    rows: rows as u16,
                },
                stdin_tx: None,
                kill_tx: None,
                pid: None,
                pty: None,
                ssh_generation: None,
                target_device_id: String::new(),
                ssh_channel: None,
                ssh_child: None,
            },
        );
    }

    /// 在真实伪终端（Windows ConPTY / Unix openpty）上拉起交互式 Shell 并将输出/退出帧推入出站队列。
    ///
    /// 伪终端不可用时自动降级为标准管道，并把 `pty_available=false` 记录在会话句柄中，使能力上报与
    /// resize 行为保持真实。
    pub fn open_process(
        self: &Arc<Self>,
        frame: &TerminalFrame,
        outbound: Arc<PriorityOutboundQueue>,
    ) -> Result<(), String> {
        let id = frame.session_id.trim().to_owned();
        if id.is_empty() {
            return Err("E_TERMINAL_INVALID_SESSION".into());
        }
        {
            let guard = self.sessions.read().expect("terminal lock");
            if guard.contains_key(&id) {
                return Ok(());
            }
            if guard.len() >= MAX_TERMINAL_SESSIONS {
                return Err("E_TERMINAL_LIMIT".into());
            }
        }

        let (cols, rows) = clamp_terminal_dimensions(
            if frame.cols > 0 { frame.cols } else { 120 },
            if frame.rows > 0 { frame.rows } else { 32 },
        );

        let spawned = spawn_with_pty(frame.shell, cols as u16, rows as u16)?;
        let PtySpawn { io, mut child, used_pty } = spawned;
        let pid = child.id();

        // Split the PTY master (or pipe triple) into independent read/write ends.
        let (stdout, stderr, mut stdin, pty) = match io {
            TerminalIo::Pty {
                reader,
                writer,
                control,
            } => (
                reader,
                None,
                writer,
                Some(control),
            ),
            TerminalIo::Pipes {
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
        let pty_backed = pty.is_some();
        let child_pid = child.id();
        tracing::debug!(
            session = %id,
            pty = pty_backed && used_pty,
            "terminal session spawned"
        );

        let (stdin_tx, mut stdin_rx) = mpsc::channel::<Vec<u8>>(64);
        let (kill_tx, mut kill_rx) = oneshot::channel::<()>();

        self.sessions.write().expect("terminal lock").insert(
            id.clone(),
            ActiveTerminalHandle {
                meta: TerminalSessionMeta {
                    session_id: id.clone(),
                    cols: cols as u16,
                    rows: rows as u16,
                },
                stdin_tx: Some(stdin_tx),
                kill_tx: Some(kill_tx),
                pid,
                pty,
                ssh_generation: None,
                target_device_id: String::new(),
                ssh_channel: None,
                ssh_child: None,
            },
        );

        // 标准输入写入协程。
        tokio::spawn(async move {
            while let Some(bytes) = stdin_rx.recv().await {
                if stdin.write_all(&bytes).await.is_err() {
                    break;
                }
                let _ = stdin.flush().await;
            }
        });

        // 输出流读取协程：PTY 只有单条合并流，管道回退时分别转发 stdout 与 stderr。
        spawn_stream_forwarder(id.clone(), stdout, Arc::clone(&outbound));
        if let Some(stderr) = stderr {
            spawn_stream_forwarder(id.clone(), stderr, Arc::clone(&outbound));
        }

        // 进程生命周期监视协程：等待自然退出或收到关闭信号后发送 `TerminalExit` 并清理句柄。
        let mgr = Arc::clone(self);
        tokio::spawn(async move {
            let mut kill_pending = true;
            let exit_code = loop {
                tokio::select! {
                    _ = &mut kill_rx, if kill_pending => {
                        kill_pending = false;
                        if let Some(pid) = child_pid {
                            terminate_terminal_tree(pid).await;
                        }
                    }
                    status = child.wait() => break status,
                }
            };
            mgr.sessions.write().expect("terminal lock").remove(&id);
            send_terminal_exit(&outbound, &id, exit_code, "").await;
        });

        Ok(())
    }

    /// 向指定活跃终端会话写入输入载荷（优先按 Base64 解码，非合法 Base64 时回退原始 UTF-8 字节）。
    pub async fn write_input(&self, session_id: &str, data: &str) -> Result<(), String> {
        let tx = {
            let guard = self.sessions.read().expect("terminal lock");
            guard
                .get(session_id)
                .and_then(|h| h.stdin_tx.clone())
                .ok_or_else(|| "E_TERMINAL_NOT_FOUND".to_owned())?
        };
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(data)
            .unwrap_or_else(|_| data.as_bytes().to_vec());
        tx.send(bytes)
            .await
            .map_err(|_| "E_TERMINAL_CLOSED".to_owned())
    }

    /// 调整指定活跃终端的窗口列/行尺寸：优先作用于真实伪终端（ConPTY / TIOCSWINSZ）。
    pub fn resize(&self, session_id: &str, cols: u16, rows: u16) {
        let (cols, rows) = clamp_terminal_dimensions(cols as i32, rows as i32);
        if let Some(h) = self
            .sessions
            .write()
            .expect("terminal lock")
            .get_mut(session_id)
        {
            h.meta.cols = cols as u16;
            h.meta.rows = rows as u16;
            if let Some(pty) = h.pty.as_ref() {
                if let Err(err) = pty.resize(cols as u16, rows as u16) {
                    tracing::warn!(session = %session_id, error = %err, "terminal resize rejected by pty backend");
                }
            }
        }
    }

    /// 主动关闭单个终端会话并终止其底层子进程。
    pub fn close(&self, session_id: &str) {
        if let Some(mut handle) = self
            .sessions
            .write()
            .expect("terminal lock")
            .remove(session_id)
        {
            if let Some(kill) = handle.kill_tx.take() {
                let _ = kill.send(());
            }
        }
    }

    /// 断线或停服时批量关闭全部终端会话并终止全部子进程，防止孤儿进程泄漏。
    pub fn close_all(&self) {
        let drained: Vec<ActiveTerminalHandle> = {
            let mut guard = self.sessions.write().expect("terminal lock");
            guard.drain().map(|(_, v)| v).collect()
        };
        for mut handle in drained {
            if let Some(kill) = handle.kill_tx.take() {
                let _ = kill.send(());
            }
        }
    }

    /// 查询当前活跃终端会话总数。
    pub fn active_count(&self) -> usize {
        self.sessions.read().expect("terminal lock").len()
    }
}

/// Kill the whole terminal process tree. A pseudo-terminal creates a session
/// leader, so the Unix negative PID reaches every child in the foreground and
/// background groups. Windows uses `taskkill /T` because ConPTY processes do
/// not share a Job Object by default.
pub(crate) async fn terminate_terminal_tree(pid: u32) {
    let pid_s = pid.to_string();
    #[cfg(unix)]
    {
        let group = format!("-{pid_s}");
        let _ = Command::new("kill")
            .args(["-TERM", &group])
            .status()
            .await;
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        let _ = Command::new("kill")
            .args(["-KILL", &group])
            .status()
            .await;
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut cmd = Command::new("taskkill");
        cmd.args(["/T", "/F", "/PID", &pid_s])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(0x0800_0000);
        let _ = cmd.status().await;
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = pid_s;
    }
}

/// 启动读取协程，将终端子进程输出按分片封装为 `terminal.output` 帧推入出站队列。
pub(crate) fn spawn_stream_forwarder<R>(
    session_id: String,
    reader: R,
    outbound: Arc<PriorityOutboundQueue>,
) where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    spawn_stream_forwarder_for(session_id, String::new(), 0, reader, outbound);
}

/// 将终端输出绑定到具体 SSH 目标与连接代，防止旧代输出污染新会话。
pub(crate) fn spawn_stream_forwarder_for<R>(
    session_id: String,
    target_device_id: String,
    generation: u64,
    mut reader: R,
    outbound: Arc<PriorityOutboundQueue>,
) where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut buf = vec![0u8; TERMINAL_CHUNK_SIZE];
        loop {
            match reader.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let encoded = base64::engine::general_purpose::STANDARD.encode(&buf[..n]);
                    let frame = TerminalFrame {
                        session_id: session_id.clone(),
                        target_device_id: target_device_id.clone(),
                        generation,
                        shell: None,
                        cols: 0,
                        rows: 0,
                        data: encoded,
                        exit_code: None,
                        error: String::new(),
                    };
                    if let Ok(env) = Envelope::new(MessageType::TerminalOutput, &frame) {
                        if let Ok(raw) = serde_json::to_string(&env) {
                            let _ = outbound.send_normal(raw).await;
                        }
                    }
                }
            }
        }
    });
}

/// 向控制端发送 `terminal.exit` 退出通知帧（seq=0）。
pub async fn send_terminal_exit(
    outbound: &PriorityOutboundQueue,
    session_id: &str,
    exit_code: Option<i32>,
    error: &str,
) {
    send_terminal_exit_for(outbound, session_id, "", 0, exit_code, error).await;
}

/// 发送带 SSH 目标与连接代标记的终端退出帧。
pub(crate) async fn send_terminal_exit_for(
    outbound: &PriorityOutboundQueue,
    session_id: &str,
    target_device_id: &str,
    generation: u64,
    exit_code: Option<i32>,
    error: &str,
) {
    let frame = TerminalFrame {
        session_id: session_id.to_owned(),
        target_device_id: target_device_id.to_owned(),
        generation,
        shell: None,
        cols: 0,
        rows: 0,
        data: String::new(),
        exit_code,
        error: error.to_owned(),
    };
    if let Ok(env) = Envelope::new(MessageType::TerminalExit, &frame) {
        if let Ok(raw) = serde_json::to_string(&env) {
            let _ = outbound.send_normal(raw).await;
        }
    }
}
