//! 浏览器交互终端 WebSocket 与在线 Agent `terminal.*` 零序号帧的双向转发实现（模型位于 `terminal_models.rs`）。

use std::process::Stdio;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket};
use base64::{engine::general_purpose::STANDARD, Engine};
use futures_util::{SinkExt, StreamExt};
use gh_protocol::{
    clamp_terminal_dimensions, MessageType, SshSessionPhase, TerminalFrame, TerminalShell,
    TERMINAL_CHUNK_SIZE,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::mpsc;

use crate::agents::peer::ConnectedPeer;
use crate::fleet::terminal_models::{TerminalWsCommand, TerminalWsEvent};
use crate::http::session::AppState;

/// 每个 PTY 读取块独立编码，但一个 UTF-8 字符可能跨越多个读取块。
#[derive(Default)]
struct TerminalOutput {
    pending: Vec<u8>,
}

impl TerminalOutput {
    fn decode(&mut self, data: &str) -> Result<String, ()> {
        if data.len() > TERMINAL_CHUNK_SIZE.div_ceil(3) * 4 {
            return Err(());
        }
        let carry = self.pending.len();
        STANDARD.decode_vec(data, &mut self.pending).map_err(|_| ())?;
        if self.pending.len() - carry > TERMINAL_CHUNK_SIZE {
            return Err(());
        }
        let mut bytes = self.pending.as_slice();
        let mut text = String::with_capacity(bytes.len());
        loop {
            match std::str::from_utf8(bytes) {
                Ok(valid) => {
                    text.push_str(valid);
                    self.pending.clear();
                    break;
                }
                Err(err) => {
                    let (valid, rest) = bytes.split_at(err.valid_up_to());
                    text.push_str(&String::from_utf8_lossy(valid));
                    if let Some(len) = err.error_len() {
                        text.push('\u{fffd}');
                        bytes = &rest[len..];
                    } else {
                        // 仅保留不完整字符的 1～3 个字节，等下一帧补全。
                        let consumed = self.pending.len() - rest.len();
                        self.pending.drain(..consumed);
                        break;
                    }
                }
            }
        }
        Ok(text)
    }
}

/// 解析浏览器终端查询参数中的 Shell 类型。
pub fn parse_terminal_shell(raw: &str) -> Option<TerminalShell> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "cmd" => Some(TerminalShell::Cmd),
        "powershell" => Some(TerminalShell::Powershell),
        "sh" => Some(TerminalShell::Sh),
        _ => None,
    }
}

/// 在浏览器 WebSocket 与在线 Agent 之间双向转发 `terminal.open` / `input` / `resize` / `output` / `exit` / `close`。
#[allow(clippy::too_many_arguments)]
pub async fn relay_terminal_websocket(
    socket: WebSocket,
    state: AppState,
    peer: ConnectedPeer,
    session_id: String,
    events_rx: mpsc::Receiver<TerminalWsEvent>,
    shell: TerminalShell,
    cols: i32,
    rows: i32,
    session_token: String,
) {
    relay_terminal_websocket_for(
        socket,
        state,
        peer,
        session_id,
        events_rx,
        shell,
        cols,
        rows,
        session_token,
        String::new(),
        0,
    )
    .await;
}

/// 在浏览器 WebSocket 与在线 Agent（或经宿主节点代理的 SSH 目标）之间双向转发终端帧。
#[allow(clippy::too_many_arguments)]
pub async fn relay_terminal_websocket_for(
    socket: WebSocket,
    state: AppState,
    peer: ConnectedPeer,
    session_id: String,
    mut events_rx: mpsc::Receiver<TerminalWsEvent>,
    shell: TerminalShell,
    cols: i32,
    rows: i32,
    session_token: String,
    target_device_id: String,
    generation: u64,
) {
    let (mut ws_tx, mut ws_rx) = socket.split();

    // 1. 下发 `terminal.open`（seq=0）给在线节点（代理 SSH 时携带目标设备 ID 与连接代）。
    if !target_device_id.is_empty()
        && !state.ssh_sessions.terminal_activity(&target_device_id, generation).await
    {
        peer.remove_terminal(&session_id);
        return;
    }
    let open_frame = TerminalFrame {
        session_id: session_id.clone(),
        target_device_id: target_device_id.clone(),
        generation,
        shell: Some(shell),
        cols,
        rows,
        data: String::new(),
        exit_code: None,
        error: String::new(),
    };
    if peer
        .send_zero_seq(MessageType::TerminalOpen, &open_frame)
        .await
        .is_err()
    {
        peer.remove_terminal(&session_id);
        let _ = send_ws_event(
            &mut ws_tx,
            &TerminalWsEvent {
                kind: "exit".into(),
                data: String::new(),
                exit_code: None,
                error: "无法连接设备终端。".into(),
            },
        )
        .await;
        return;
    }

    // 2. 双向转发循环，并每 20 秒复核浏览器登录会话是否有效（注销或过期立即切断，对齐 Stage 5 F07）。
    let mut output = TerminalOutput::default();
    let mut session_check = tokio::time::interval(Duration::from_secs(20));
    session_check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            ev = events_rx.recv() => {
                match ev {
                    Some(mut event) => {
                        if peer.terminal_base64 && event.kind == "output" {
                            match output.decode(&event.data) {
                                Ok(text) if text.is_empty() => continue,
                                Ok(text) => event.data = text,
                                Err(()) => {
                                    event.kind = "exit".into();
                                    event.data.clear();
                                    event.error = "节点返回的终端数据编码无效或超出大小限制。".into();
                                }
                            }
                        }
                        let is_exit = event.kind == "exit";
                        if send_ws_event(&mut ws_tx, &event).await.is_err() || is_exit {
                            break;
                        }
                    }
                    None => {
                        let _ = send_ws_event(
                            &mut ws_tx,
                            &TerminalWsEvent {
                                kind: "exit".into(),
                                data: String::new(),
                                exit_code: None,
                                error: "设备终端连接已中断。".into(),
                            },
                        ).await;
                        break;
                    }
                }
            }
            _ = session_check.tick() => {
                if state.auth.verify_session(&session_token).await.is_err() {
                    break;
                }
                if !target_device_id.is_empty()
                    && !state.ssh_sessions.get(&target_device_id).is_some_and(|r| {
                        r.generation == generation && r.phase == SshSessionPhase::Ready
                    })
                {
                    break;
                }
                if ws_tx.send(Message::Ping(Vec::new())).await.is_err() {
                    break;
                }
            }
            incoming = ws_rx.next() => {
                let text = match incoming {
                    Some(Ok(Message::Text(t))) => t,
                    Some(Ok(Message::Ping(_))) | Some(Ok(Message::Pong(_))) => continue,
                    _ => break,
                };
                let Ok(cmd) = serde_json::from_str::<TerminalWsCommand>(&text) else {
                    break;
                };
                match cmd.kind.as_str() {
                    "input" => {
                        if cmd.data.len() > TERMINAL_CHUNK_SIZE {
                            break;
                        }
                        if !cmd.data.is_empty() {
                            if !target_device_id.is_empty()
                                && !state.ssh_sessions.terminal_activity(&target_device_id, generation).await
                            {
                                break;
                            }
                            let frame = TerminalFrame {
                                session_id: session_id.clone(),
                                target_device_id: target_device_id.clone(),
                                generation,
                                shell: None,
                                cols: 0,
                                rows: 0,
                                data: if peer.terminal_base64 {
                                    STANDARD.encode(cmd.data.as_bytes())
                                } else {
                                    cmd.data
                                },
                                exit_code: None,
                                error: String::new(),
                            };
                            if peer.send_zero_seq(MessageType::TerminalInput, &frame).await.is_err() {
                                break;
                            }
                        }
                    }
                    "resize" => {
                        let (w, h) = clamp_terminal_dimensions(cmd.cols, cmd.rows);
                        let frame = TerminalFrame {
                            session_id: session_id.clone(),
                            target_device_id: target_device_id.clone(),
                            generation,
                            shell: None,
                            cols: w,
                            rows: h,
                            data: String::new(),
                            exit_code: None,
                            error: String::new(),
                        };
                        if peer.send_zero_seq(MessageType::TerminalResize, &frame).await.is_err() {
                            break;
                        }
                    }
                    _ => break,
                }
            }
        }
    }

    // 3. 清理本地会话路由并向节点发送 `terminal.close` 释放 PTY/ConPTY。
    peer.remove_terminal(&session_id);
    let close_frame = TerminalFrame {
        session_id,
        target_device_id,
        generation,
        shell: None,
        cols: 0,
        rows: 0,
        data: String::new(),
        exit_code: None,
        error: String::new(),
    };
    let _ = peer.send_zero_seq(MessageType::TerminalClose, &close_frame).await;
    let _ = ws_tx.close().await;
}

/// 为控制器直连 SSH 设备建立交互式终端 WebSocket 转发，并在断连或会话代变更时清理子进程与临时凭据。
pub async fn relay_direct_ssh_terminal_websocket(
    socket: WebSocket,
    state: AppState,
    device_id: String,
    generation: u64,
    cols: i32,
    rows: i32,
    session_token: String,
) {
    let (mut ws_tx, mut ws_rx) = socket.split();
    if !state.ssh_sessions.terminal_activity(&device_id, generation).await {
        return;
    }
    let ctx = match crate::fleet::prepare_direct_ssh_context(&state, &device_id, generation).await {
        Ok(c) => c,
        Err(err) => {
            let _ = send_ws_event(
                &mut ws_tx,
                &TerminalWsEvent {
                    kind: "exit".into(),
                    data: String::new(),
                    exit_code: None,
                    error: err,
                },
            )
            .await;
            let _ = ws_tx.close().await;
            return;
        }
    };

    let port_s = ctx.port.to_string();
    let target = format!("{}@{}", ctx.username, ctx.host);
    let kh_opt = format!("UserKnownHostsFile={}", ctx.known_hosts.to_string_lossy());
    let mut cmd = Command::new("ssh");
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
        "ServerAliveInterval=15",
        "-o",
        "ServerAliveCountMax=3",
        "-o",
        "LogLevel=ERROR",
    ]);
    if let Some(ref kf) = ctx.key_file {
        cmd.args([
            "-o",
            "BatchMode=yes",
            "-o",
            "IdentitiesOnly=yes",
            "-i",
            &kf.to_string_lossy(),
        ]);
    } else if let Some(ref af) = ctx.askpass_file {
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
        cmd.env("SSH_ASKPASS", af);
        cmd.env("GH_SSH_ASKPASS_SECRET", &ctx.askpass_secret);
        cmd.env("SSH_ASKPASS_REQUIRE", "force");
        cmd.env("DISPLAY", "ghosthand:0");
    }
    cmd.env("TERM", "xterm-256color")
        .env("COLUMNS", cols.to_string())
        .env("LINES", rows.to_string())
        .arg(&target)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(_) => {
            let _ = send_ws_event(
                &mut ws_tx,
                &TerminalWsEvent {
                    kind: "exit".into(),
                    data: String::new(),
                    exit_code: None,
                    error: "无法启动控制器直连 SSH 终端进程。".into(),
                },
            )
            .await;
            let _ = ws_tx.close().await;
            return;
        }
    };

    let mut stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let (out_tx, mut out_rx) = mpsc::channel::<String>(64);

    if let Some(mut reader) = stdout {
        let tx = out_tx.clone();
        tokio::spawn(async move {
            let mut buf = [0u8; 4096];
            while let Ok(n) = reader.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                let text = String::from_utf8_lossy(&buf[..n]).into_owned();
                if tx.send(text).await.is_err() {
                    break;
                }
            }
        });
    }
    if let Some(mut reader) = stderr {
        let tx = out_tx.clone();
        tokio::spawn(async move {
            let mut buf = [0u8; 4096];
            while let Ok(n) = reader.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                let text = String::from_utf8_lossy(&buf[..n]).into_owned();
                if tx.send(text).await.is_err() {
                    break;
                }
            }
        });
    }
    drop(out_tx);

    let mut session_check = tokio::time::interval(Duration::from_secs(20));
    session_check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            chunk = out_rx.recv() => {
                match chunk {
                    Some(data) => {
                        if send_ws_event(
                            &mut ws_tx,
                            &TerminalWsEvent {
                                kind: "output".into(),
                                data,
                                exit_code: None,
                                error: String::new(),
                            },
                        ).await.is_err() {
                            break;
                        }
                    }
                    None => {
                        let code = child.wait().await.ok().and_then(|s| s.code());
                        let _ = send_ws_event(
                            &mut ws_tx,
                            &TerminalWsEvent {
                                kind: "exit".into(),
                                data: String::new(),
                                exit_code: code,
                                error: String::new(),
                            },
                        ).await;
                        break;
                    }
                }
            }
            _ = session_check.tick() => {
                if state.auth.verify_session(&session_token).await.is_err()
                    || !state.ssh_sessions.get(&device_id).is_some_and(|r| {
                        r.generation == generation && r.phase == SshSessionPhase::Ready
                    })
                {
                    break;
                }
                if ws_tx.send(Message::Ping(Vec::new())).await.is_err() {
                    break;
                }
            }
            incoming = ws_rx.next() => {
                let text = match incoming {
                    Some(Ok(Message::Text(t))) => t,
                    Some(Ok(Message::Ping(_))) | Some(Ok(Message::Pong(_))) => continue,
                    _ => break,
                };
                let Ok(cmd) = serde_json::from_str::<TerminalWsCommand>(&text) else {
                    break;
                };
                match cmd.kind.as_str() {
                    "input" => {
                        if cmd.data.len() > TERMINAL_CHUNK_SIZE {
                            break;
                        }
                        if !cmd.data.is_empty() {
                            if !state.ssh_sessions.terminal_activity(&device_id, generation).await {
                                break;
                            }
                            if let Some(ref mut writer) = stdin {
                                if writer.write_all(cmd.data.as_bytes()).await.is_err()
                                    || writer.flush().await.is_err()
                                {
                                    break;
                                }
                            }
                        }
                    }
                    "resize" => {
                        let _ = clamp_terminal_dimensions(cmd.cols, cmd.rows);
                    }
                    _ => break,
                }
            }
        }
    }

    drop(stdin);
    let _ = child.kill().await;
    let _ = child.wait().await;
    drop(ctx);
    let _ = ws_tx.close().await;
}

/// 将单条终端事件序列化为 JSON 文本写入浏览器 WebSocket。
async fn send_ws_event(
    ws_tx: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    event: &TerminalWsEvent,
) -> Result<(), ()> {
    let raw = serde_json::to_string(event).map_err(|_| ())?;
    ws_tx.send(Message::Text(raw)).await.map_err(|_| ())
}
