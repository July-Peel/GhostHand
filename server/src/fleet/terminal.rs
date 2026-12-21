//! 浏览器交互终端 WebSocket 与在线 Agent `terminal.*` 零序号帧的双向转发实现（模型位于 `terminal_models.rs`）。

use std::time::Duration;

use axum::extract::ws::{Message, WebSocket};
use futures_util::{SinkExt, StreamExt};
use gh_protocol::{
    clamp_terminal_dimensions, MessageType, TerminalFrame, TerminalShell, TERMINAL_CHUNK_SIZE,
};
use tokio::sync::mpsc;

use crate::agents::peer::ConnectedPeer;
use crate::fleet::terminal_models::{TerminalWsCommand, TerminalWsEvent};
use crate::http::session::AppState;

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
    mut events_rx: mpsc::Receiver<TerminalWsEvent>,
    shell: TerminalShell,
    cols: i32,
    rows: i32,
    session_token: String,
) {
    let (mut ws_tx, mut ws_rx) = socket.split();

    // 1. 下发 `terminal.open`（seq=0）给在线节点。
    let open_frame = TerminalFrame {
        session_id: session_id.clone(),
        target_device_id: String::new(),
        generation: 0,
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
    let mut session_check = tokio::time::interval(Duration::from_secs(20));
    session_check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            biased;
            ev = events_rx.recv() => {
                match ev {
                    Some(event) => {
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
                            let frame = TerminalFrame {
                                session_id: session_id.clone(),
                                target_device_id: String::new(),
                                generation: 0,
                                shell: None,
                                cols: 0,
                                rows: 0,
                                data: cmd.data,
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
                            target_device_id: String::new(),
                            generation: 0,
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
        target_device_id: String::new(),
        generation: 0,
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

/// 将单条终端事件序列化为 JSON 文本写入浏览器 WebSocket。
async fn send_ws_event(
    ws_tx: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    event: &TerminalWsEvent,
) -> Result<(), ()> {
    let raw = serde_json::to_string(event).map_err(|_| ())?;
    ws_tx.send(Message::Text(raw)).await.map_err(|_| ())
}
