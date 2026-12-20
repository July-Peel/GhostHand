//! 交互式终端会话生命周期与真实子进程壳桥接实现：确保关闭或断线时彻底回收子进程与句柄（对齐 H02.4）。

use std::process::Stdio;
use std::sync::Arc;

use base64::Engine as _;
use gh_protocol::{
    clamp_terminal_dimensions, Envelope, MessageType, TerminalFrame, TerminalShell,
    MAX_TERMINAL_SESSIONS, TERMINAL_CHUNK_SIZE,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};
#[cfg(unix)]
use std::os::unix::process::CommandExt;

use crate::integrations::terminal_models::{
    ActiveTerminalHandle, TerminalManager, TerminalSessionMeta,
};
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
            },
        );
    }

    /// 拉起真实交互式子进程壳（Windows `cmd`/`powershell` 或 Unix `/bin/sh`）并将输出/退出帧推入出站队列。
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

        let mut cmd = build_shell_command(frame.shell);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("COLUMNS", cols.to_string())
            .env("LINES", rows.to_string())
            .kill_on_drop(true);
        #[cfg(unix)]
        unsafe {
            cmd.pre_exec(|| {
                // Every terminal gets an independent process group. This makes
                // cancellation and disconnect cleanup cover grandchildren too.
                extern "C" { fn setpgid(pid: i32, pgid: i32) -> i32; }
                if setpgid(0, 0) != 0 { return Err(std::io::Error::last_os_error()); }
                Ok(())
            });
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("spawn terminal shell failed: {e}"))?;
        let mut child_stdin = child
            .stdin
            .take()
            .ok_or_else(|| "terminal child stdin missing".to_owned())?;
        let child_stdout = child
            .stdout
            .take()
            .ok_or_else(|| "terminal child stdout missing".to_owned())?;
        let child_stderr = child
            .stderr
            .take()
            .ok_or_else(|| "terminal child stderr missing".to_owned())?;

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
                pid: child.id(),
            },
        );

        // 标准输入写入协程。
        tokio::spawn(async move {
            while let Some(bytes) = stdin_rx.recv().await {
                if child_stdin.write_all(&bytes).await.is_err() {
                    break;
                }
                let _ = child_stdin.flush().await;
            }
        });

        // 标准输出与标准错误流读取协程（均转为 Base64 `TerminalOutput` 帧发往控制端）。
        spawn_stream_forwarder(id.clone(), child_stdout, Arc::clone(&outbound));
        spawn_stream_forwarder(id.clone(), child_stderr, Arc::clone(&outbound));

        // 进程生命周期监视协程：等待自然退出或收到关闭信号后发送 `TerminalExit` 并清理句柄。
        let mgr = Arc::clone(self);
        tokio::spawn(async move {
            let exit_code = tokio::select! {
                _ = &mut kill_rx => {
                    #[cfg(unix)]
                    if let Some(pid) = child.id() {
                        let group = format!("-{pid}");
                        let _ = Command::new("kill").args(["-TERM", &group]).status().await;
                        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                        let _ = Command::new("kill").args(["-KILL", &group]).status().await;
                    }
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    None
                }
                status = child.wait() => {
                    status.ok().and_then(|s| s.code())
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

    /// 调整指定活跃终端的窗口列/行尺寸元数据。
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
            #[cfg(unix)]
            if let Some(pid) = h.pid {
                let _ = std::process::Command::new("stty")
                    .args(["-F", &format!("/proc/{pid}/fd/0"), "cols", &cols.to_string(), "rows", &rows.to_string()])
                    .status();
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

/// 根据目标平台与请求壳类型构造子进程命令。
fn build_shell_command(shell: Option<TerminalShell>) -> Command {
    #[cfg(windows)]
    {
        match shell.unwrap_or(TerminalShell::Cmd) {
            TerminalShell::Powershell => {
                let mut c = Command::new("powershell.exe");
                c.args(["-NoLogo", "-NoProfile"]);
                c
            }
            TerminalShell::Cmd | TerminalShell::Sh => Command::new("cmd.exe"),
        }
    }
    #[cfg(not(windows))]
    {
        let _ = shell;
        let mut c = Command::new("/bin/sh");
        c.arg("-i");
        c
    }
}

/// 启动读取协程，将终端子进程输出按分片封装为 `terminal.output` 帧推入出站队列。
fn spawn_stream_forwarder<R>(
    session_id: String,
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
                        target_device_id: String::new(),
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
    let frame = TerminalFrame {
        session_id: session_id.to_owned(),
        target_device_id: String::new(),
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
