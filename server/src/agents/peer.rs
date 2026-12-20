//! 已连接 Agent 节点句柄：包含有界发送通道、协商能力标志、outbox 唤醒信号、终端会话路由与主动断连信号。

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use gh_protocol::{Envelope, MessageType, MAX_TERMINAL_SESSIONS};
use serde::Serialize;
use tokio::sync::{mpsc, watch, Notify};

use crate::fleet::terminal_models::TerminalWsEvent;

/// 单个在线节点允许挂起的最大外部 MCP 即时工具调用数，防止异常客户端耗尽内存（Doc 08 §13）。
pub const MAX_MCP_PENDING_PER_PEER: usize = 64;

/// 在线 Agent 会话句柄。
#[derive(Clone)]
pub struct ConnectedPeer {
    pub device_id: String,
    pub conn_gen: u64,
    pub heartbeat_sec: i32,
    pub probe_v1: bool,
    pub host_v1: bool,
    pub music_jobs_v1: bool,
    pub music_engine_ready: bool,
    pub(crate) tts_ready: bool,
    pub verify_max: usize,
    pub(crate) source_push: Arc<tokio::sync::Mutex<()>>,
    pub(crate) script_tickets: Arc<tokio::sync::Mutex<std::collections::HashSet<String>>>,
    pub(crate) browser_supported: bool,
    pub(crate) browser_queries: Arc<
        tokio::sync::Mutex<
            HashMap<String, tokio::sync::oneshot::Sender<gh_protocol::DesktopResult>>,
        >,
    >,
    pub(crate) verify_pending: Arc<
        tokio::sync::Mutex<
            HashMap<String, tokio::sync::oneshot::Sender<gh_protocol::MusicSourceVerifyReply>>,
        >,
    >,
    /// 外部 MCP 与跨设备即时工具调用的待返回结果映射表（按 `(conn_gen, call_id)` 隔离，防止迟到结果污染新连接代）。
    pub(crate) mcp_pending: Arc<
        tokio::sync::Mutex<
            HashMap<(u64, String), tokio::sync::oneshot::Sender<gh_protocol::MCPResult>>,
        >,
    >,
    /// RDP 预检/解锁/锁屏操作的待返回结果映射表（按 `operation_id` 索引）。
    pub(crate) rdp_pending: Arc<
        tokio::sync::Mutex<
            HashMap<String, tokio::sync::oneshot::Sender<gh_protocol::DesktopResult>>,
        >,
    >,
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
            music_engine_ready: false,
            tts_ready: false,
            verify_max: 0,
            source_push: Default::default(),
            script_tickets: Default::default(),
            browser_supported: false,
            browser_queries: Default::default(),
            verify_pending: Default::default(),
            mcp_pending: Default::default(),
            rdp_pending: Default::default(),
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

    /// 按 `(conn_gen, call_id)` 登记一次外部 MCP 工具调用等待槽位（受单节点上限保护）。
    pub async fn register_mcp_pending(
        &self,
        call_id: String,
    ) -> Result<tokio::sync::oneshot::Receiver<gh_protocol::MCPResult>, &'static str> {
        let mut map = self.mcp_pending.lock().await;
        map.retain(|_, tx| !tx.is_closed());
        if map.len() >= MAX_MCP_PENDING_PER_PEER {
            return Err("目标设备并发 MCP 调用已达上限，请稍后重试。");
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        map.insert((self.conn_gen, call_id), tx);
        Ok(rx)
    }

    /// 将同一连接代 `conn_gen` 返回的 `MCPResult` 精确投递给等待者；旧代迟到结果直接丢弃。
    pub async fn complete_mcp_pending(
        &self,
        conn_gen: u64,
        result: gh_protocol::MCPResult,
    ) -> bool {
        if conn_gen != self.conn_gen {
            return false;
        }
        if let Some(tx) = self
            .mcp_pending
            .lock()
            .await
            .remove(&(conn_gen, result.call_id.clone()))
        {
            let _ = tx.send(result);
            true
        } else {
            false
        }
    }

    /// 幂等清理指定 `call_id` 的挂起等待槽位（成功、失败、超时、断线或取消路径均须调用）。
    pub async fn remove_mcp_pending(&self, call_id: &str) {
        self.mcp_pending
            .lock()
            .await
            .remove(&(self.conn_gen, call_id.to_owned()));
    }

    /// 连接断开时清空本连接代全部挂起等待项，立即唤醒所有等待者并释放内存。
    pub async fn clear_mcp_pending(&self) {
        self.mcp_pending.lock().await.clear();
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

#[cfg(test)]
mod tests {
    use super::*;

    /// 校验 MCP pending 按 `(conn_gen, call_id)` 隔离：旧连接代迟到结果被丢弃，超限被拒绝，断连全量清理。
    #[tokio::test]
    async fn mcp_pending_isolates_conn_gen_enforces_cap_and_clears_on_disconnect() {
        let (tx, _rx) = mpsc::channel(8);
        let (close_tx, _close_rx) = watch::channel(false);
        let peer = ConnectedPeer::new(
            "01ARZ3NDEKTSV4RRFFQ69G5FAV".into(),
            2,
            30,
            false,
            false,
            false,
            false,
            false,
            tx,
            close_tx,
            Arc::new(Notify::new()),
        );

        let rx = peer.register_mcp_pending("call-1".into()).await.unwrap();

        // 来自旧连接代 conn_gen=1 的同 call_id 迟到结果必须被忽略。
        let stale = gh_protocol::MCPResult {
            task_id: "t1".into(),
            call_id: "call-1".into(),
            data: None,
            attachment_id: String::new(),
            error: String::new(),
        };
        assert!(!peer.complete_mcp_pending(1, stale).await);

        // 正确连接代 conn_gen=2 的结果精确投递。
        let fresh = gh_protocol::MCPResult {
            task_id: "t1".into(),
            call_id: "call-1".into(),
            data: None,
            attachment_id: String::new(),
            error: String::new(),
        };
        assert!(peer.complete_mcp_pending(2, fresh).await);
        assert_eq!(rx.await.unwrap().call_id, "call-1");

        // 校验单节点 pending 上限（64）与断连一键清空。
        let mut holders = Vec::new();
        for i in 0..MAX_MCP_PENDING_PER_PEER {
            holders.push(
                peer.register_mcp_pending(format!("c-{i}"))
                    .await
                    .expect("within cap"),
            );
        }
        assert!(peer.register_mcp_pending("c-overflow".into()).await.is_err());

        peer.clear_mcp_pending().await;
        for rx_item in holders {
            assert!(rx_item.await.is_err(), "cleared pending must wake caller with Err");
        }
    }
}
