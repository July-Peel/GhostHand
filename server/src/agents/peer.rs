//! 已连接 Agent 节点句柄：包含有界发送通道、协商能力标志、outbox 唤醒信号、终端会话路由与主动断连信号。

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use gh_protocol::{Envelope, MessageType, MAX_TERMINAL_SESSIONS};
use serde::Serialize;
use tokio::sync::{mpsc, watch, Notify};

use crate::fleet::terminal_models::TerminalWsEvent;

/// 在线 Agent 会话句柄。
#[derive(Clone)]
pub struct ConnectedPeer {
    pub device_id: String,
    pub conn_gen: u64,
    pub heartbeat_sec: i32,
    pub probe_v1: bool,
    pub host_v1: bool,
    pub music_jobs_v1: bool,
    pub music_download_manage: bool,
    pub terminal_operations: bool,
    tx: mpsc::Sender<String>,
    close_tx: watch::Sender<bool>,
    outbox_notify: Arc<Notify>,
    terminals: Arc<RwLock<HashMap<String, mpsc::Sender<TerminalWsEvent>>>>,
}

impl ConnectedPeer {
    /// 创建新的在线节点会话句柄。
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        device_id: String,
        conn_gen: u64,
        heartbeat_sec: i32,
        probe_v1: bool,
        host_v1: bool,
        music_jobs_v1: bool,
        music_download_manage: bool,
        terminal_operations: bool,
        tx: mpsc::Sender<String>,
        close_tx: watch::Sender<bool>,
        outbox_notify: Arc<Notify>,
    ) -> Self {
        Self {
            device_id,
            conn_gen,
            heartbeat_sec,
            probe_v1,
            host_v1,
            music_jobs_v1,
            music_download_manage,
            terminal_operations,
            tx,
            close_tx,
            outbox_notify,
            terminals: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// 唤醒当前连接的 `outbox` 可靠下发循环，立即发送待下发的运维、更新或任务帧。
    pub fn wake_outbox(&self) {
        self.outbox_notify.notify_one();
    }

    /// 主动触发当前连接关闭（撤销、删设备或同设备新连接顶替旧连接时调用，T3 修复）。
    pub fn force_close(&self) {
        let _ = self.close_tx.send(true);
    }

    /// 注册一个交互终端会话路由（受单节点最大并发终端数限制）。
    pub fn register_terminal(
        &self,
        session_id: String,
    ) -> Result<mpsc::Receiver<TerminalWsEvent>, &'static str> {
        if !self.terminal_operations {
            return Err("unsupported");
        }
        let mut map = self.terminals.write().expect("peer terminals lock");
        if map.len() >= MAX_TERMINAL_SESSIONS {
            return Err("busy");
        }
        let (tx, rx) = mpsc::channel(64);
        map.insert(session_id, tx);
        Ok(rx)
    }

    /// 注销已结束的交互终端会话路由。
    pub fn remove_terminal(&self, session_id: &str) {
        self.terminals
            .write()
            .expect("peer terminals lock")
            .remove(session_id);
    }

    /// 将节点上报的终端输出或退出事件路由至对应浏览器 WebSocket 会话。
    pub fn deliver_terminal_event(&self, session_id: &str, event: TerminalWsEvent) {
        let remove = event.kind == "exit";
        let sender = {
            let mut map = self.terminals.write().expect("peer terminals lock");
            if remove {
                map.remove(session_id)
            } else {
                map.get(session_id).cloned()
            }
        };
        if let Some(tx) = sender {
            let _ = tx.try_send(event);
        }
    }

    /// 节点断开时通知并关闭该节点下的全部交互终端会话。
    pub fn detach_all_terminals(&self) {
        let drained: Vec<mpsc::Sender<TerminalWsEvent>> = self
            .terminals
            .write()
            .expect("peer terminals lock")
            .drain()
            .map(|(_, tx)| tx)
            .collect();
        for tx in drained {
            let _ = tx.try_send(TerminalWsEvent {
                kind: "exit".into(),
                data: String::new(),
                exit_code: None,
                error: "设备终端连接已中断。".into(),
            });
        }
    }

    /// 发送序列化后的协议信封。
    pub async fn send_envelope(&self, env: &Envelope) -> Result<(), String> {
        let raw = serde_json::to_string(env).map_err(|e| e.to_string())?;
        self.tx
            .send(raw)
            .await
            .map_err(|_| "peer disconnected".to_owned())
    }

    /// 发送 `seq = 0` 控制或扩展帧。
    pub async fn send_zero_seq<T: Serialize>(
        &self,
        msg_type: MessageType,
        payload: &T,
    ) -> Result<(), String> {
        let env = Envelope::new(msg_type, payload).map_err(|e| e.to_string())?;
        self.send_envelope(&env).await
    }
}
