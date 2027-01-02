//! 已连接 Agent 节点句柄：包含有界发送通道、协商能力标志、outbox 唤醒信号、终端会话路由与主动断连信号。

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use gh_protocol::{Envelope, MessageType, MAX_TERMINAL_SESSIONS};
use serde::Serialize;
use tokio::sync::{mpsc, watch, Notify};

use crate::fleet::terminal_models::TerminalWsEvent;

/// 单个在线节点允许挂起的最大外部 MCP 即时工具调用数，防止异常客户端耗尽内存（Doc 08 §13）。
pub const MAX_MCP_PENDING_PER_PEER: usize = 64;

#[derive(PartialEq, Eq)]
pub(crate) enum ReplySource {
    Native,
    Speech,
    PlaybackStatus,
    Files { target: String, generation: u64 },
    Sms,
    Ssh { target: String, generation: u64 },
}

struct PendingCall {
    source: ReplySource,
    task_id: Option<String>,
    tx: tokio::sync::oneshot::Sender<gh_protocol::MCPResult>,
    token: Arc<()>,
}
type PendingMap = Arc<std::sync::Mutex<HashMap<(u64, String), PendingCall>>>;

/// Cancelling the caller releases its exact slot, even when a call ID is reused.
pub struct PendingReply {
    rx: tokio::sync::oneshot::Receiver<gh_protocol::MCPResult>,
    pending: PendingMap,
    key: (u64, String),
    token: Arc<()>,
}

impl std::future::Future for PendingReply {
    type Output = Result<gh_protocol::MCPResult, tokio::sync::oneshot::error::RecvError>;
    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        std::future::Future::poll(std::pin::Pin::new(&mut self.rx), cx)
    }
}

impl Drop for PendingReply {
    fn drop(&mut self) {
        let mut map = self.pending.lock().expect("pending calls");
        if map
            .get(&self.key)
            .is_some_and(|entry| Arc::ptr_eq(&entry.token, &self.token))
        {
            map.remove(&self.key);
        }
    }
}

type DesktopSender=tokio::sync::oneshot::Sender<gh_protocol::DesktopResult>;
#[derive(Default,Clone)]
pub(crate) struct DesktopQueries(Arc<std::sync::Mutex<HashMap<(u64,String),(MessageType,DesktopSender,Arc<()>)>>>);

pub(crate) struct DesktopSlot {
    queries: DesktopQueries,
    key:(u64,String),
    token:Arc<()>,
}

impl Drop for DesktopSlot {
    fn drop(&mut self){
        let mut map=self.queries.0.lock().expect("desktop queries");
        if map.get(&self.key).is_some_and(|entry|Arc::ptr_eq(&entry.2,&self.token)){
            map.remove(&self.key);
        }
    }
}

impl DesktopQueries {
    pub(crate) fn register(&self,generation:u64,id:&str,kind:MessageType)->Option<(DesktopSlot,tokio::sync::oneshot::Receiver<gh_protocol::DesktopResult>)>{
        let mut map=self.0.lock().expect("desktop queries");
        let key=(generation,id.to_owned());
        let browser=kind==MessageType::BrowserExtStatus;
        let count=map.values().filter(|entry|(entry.0==MessageType::BrowserExtStatus)==browser).count();
        if map.contains_key(&key) || count>=if browser {4}else{1} {return None;}
        let token=Arc::new(());
        let (tx,rx)=tokio::sync::oneshot::channel();
        map.insert(key.clone(),(kind,tx,token.clone()));
        Some((DesktopSlot{queries:self.clone(),key,token},rx))
    }
    pub(crate) fn complete(&self,generation:u64,result:gh_protocol::DesktopResult){
        let key=(generation,result.operation_id.clone());
        let mut map=self.0.lock().expect("desktop queries");
        if map.get(&key).is_some_and(|entry|entry.0==result.kind){
            if let Some((_,tx,_))=map.remove(&key){let _=tx.send(result);}
        }
    }
    pub(crate) fn clear(&self){self.0.lock().expect("desktop queries").clear();}
}

#[derive(Clone)]
struct TerminalRoute {
    target: String,
    generation: u64,
    tx: mpsc::Sender<TerminalWsEvent>,
}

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
    pub(crate) probe_push: Arc<tokio::sync::Mutex<()>>,
    pub(crate) source_push: Arc<tokio::sync::Mutex<()>>,
    pub(crate) tts_push: Arc<tokio::sync::Mutex<()>>,
    pub(crate) script_tickets: Arc<tokio::sync::Mutex<std::collections::HashSet<String>>>,
    pub(crate) browser_supported: bool,
    pub(crate) desktop_queries: DesktopQueries,
    pub(crate) verify_pending: Arc<
        std::sync::Mutex<
            HashMap<String, tokio::sync::oneshot::Sender<gh_protocol::MusicSourceVerifyReply>>,
        >,
    >,
    /// 外部 MCP 与跨设备即时工具调用的待返回结果映射表（按 `(conn_gen, call_id)` 隔离，防止迟到结果污染新连接代）。
    mcp_pending: PendingMap,
    pub(crate) mcp_updated_at: Arc<std::sync::atomic::AtomicI64>,
    pub music_download_manage: bool,
    pub music_strict_quality: bool,
    pub terminal_operations: bool,
    pub(crate) file_operations: bool,
    pub(crate) sms_operations: bool,
    pub(crate) ssh_relay_v1: bool,
    /// Rust Core 2.x 用 Base64 传输 PTY 字节，旧版 Go Core 直接收发文本。
    pub(crate) terminal_base64: bool,
    tx: mpsc::Sender<String>,
    close_tx: watch::Sender<bool>,
    outbox_notify: Arc<Notify>,
    terminals: Arc<RwLock<HashMap<String, TerminalRoute>>>,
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
            probe_push: Default::default(),
            source_push: Default::default(),
            tts_push: Default::default(),
            script_tickets: Default::default(),
            browser_supported: false,
            desktop_queries: Default::default(),
            verify_pending: Default::default(),
            mcp_pending: Default::default(),
            mcp_updated_at: Default::default(),
            music_download_manage,
            music_strict_quality: false,
            terminal_operations,
            file_operations: false,
            sms_operations: false,
            ssh_relay_v1: false,
            terminal_base64: false,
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
        self.close_tx.send_replace(true);
        self.desktop_queries.clear();
        self.verify_pending.lock().expect("pending verifications").clear();
        self.mcp_pending.lock().expect("pending calls").clear();
    }

    /// 按 `(conn_gen, call_id)` 登记一次外部 MCP 工具调用等待槽位（受单节点上限保护）。
    pub async fn register_mcp_pending(
        &self,
        call_id: String,
    ) -> Result<PendingReply, &'static str> {
        self.register_task_pending(call_id, None)
    }

    pub(crate) fn register_task_pending(
        &self,
        call_id: String,
        task_id: Option<String>,
    ) -> Result<PendingReply, &'static str> {
        self.register_scoped_pending(call_id, task_id, ReplySource::Native)
    }

    pub(crate) fn register_scoped_pending(
        &self,
        call_id: String,
        task_id: Option<String>,
        source: ReplySource,
    ) -> Result<PendingReply, &'static str> {
        let mut map = self.mcp_pending.lock().expect("pending calls");
        if *self.close_tx.borrow() {
            return Err("目标设备已断开连接。");
        }
        let key = (self.conn_gen, call_id);
        if key.1.is_empty() || map.contains_key(&key) {
            return Err("MCP 调用标识为空或重复。");
        }
        if map.len() >= MAX_MCP_PENDING_PER_PEER {
            return Err("目标设备并发 MCP 调用已达上限，请稍后重试。");
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        let token = Arc::new(());
        map.insert(
            key.clone(),
            PendingCall {
                source,
                task_id,
                tx,
                token: token.clone(),
            },
        );
        Ok(PendingReply {
            rx,
            pending: self.mcp_pending.clone(),
            key,
            token,
        })
    }

    // A refused assignment can terminate before a tool result is ever sent.
    pub(crate) fn fail_native_task(&self, generation: u64, result: gh_protocol::TaskResultPayload) {
        use gh_protocol::TaskState;
        let fallback = match result.state {
            TaskState::Cancelled => "E_CANCELLED",
            TaskState::Expired => "E_TIMEOUT",
            TaskState::Unknown => "E_EXTERNAL_UNKNOWN",
            TaskState::Failed => "E_INTERNAL",
            _ => return,
        };
        let code = result
            .error_code
            .and_then(|e| serde_json::to_value(e).ok())
            .and_then(|v| v.as_str().map(str::to_owned))
            .filter(|s| s.starts_with("E_"))
            .unwrap_or_else(|| fallback.to_owned());
        let mut pending = self.mcp_pending.lock().expect("pending calls");
        let key = pending.iter().find_map(|(key, slot)| {
            (key.0 == generation
                && slot.source == ReplySource::Native
                && slot.task_id.as_deref() == Some(result.task_id.as_str()))
            .then(|| key.clone())
        });
        if let Some(key) = key {
            if let Some(slot) = pending.remove(&key) {
                let _ = slot.tx.send(gh_protocol::MCPResult {
                    task_id: result.task_id,
                    call_id: key.1,
                    error: code,
                    data: None,
                    attachment_id: String::new(),
                });
            }
        }
    }

    pub async fn complete_mcp_pending(
        &self,
        conn_gen: u64,
        result: gh_protocol::MCPResult,
    ) -> bool {
        self.complete_scoped_pending(conn_gen, result, ReplySource::Native)
    }

    pub(crate) fn complete_scoped_pending(
        &self,
        conn_gen: u64,
        result: gh_protocol::MCPResult,
        source: ReplySource,
    ) -> bool {
        if conn_gen != self.conn_gen {
            return false;
        }
        let key = (conn_gen, result.call_id.clone());
        let entry = {
            let mut map = self.mcp_pending.lock().expect("pending calls");
            if !map.get(&key).is_some_and(|call| {
                call.source == source
                    && call
                        .task_id
                        .as_ref()
                        .map_or(true, |id| id == &result.task_id)
            }) {
                return false;
            }
            map.remove(&key)
        };
        entry.is_some_and(|call| call.tx.send(result).is_ok())
    }

    pub async fn remove_mcp_pending(&self, call_id: &str) {
        self.mcp_pending
            .lock()
            .expect("pending calls")
            .remove(&(self.conn_gen, call_id.to_owned()));
    }

    pub async fn clear_mcp_pending(&self) {
        let pending = std::mem::take(&mut *self.mcp_pending.lock().expect("pending calls"));
        drop(pending);
    }

    /// 注册一个交互终端会话路由（受单节点最大并发终端数限制）。
    pub fn register_terminal(
        &self,
        session_id: String,
        target: &str,
        generation: u64,
    ) -> Result<mpsc::Receiver<TerminalWsEvent>, &'static str> {
        if !self.terminal_operations {
            return Err("unsupported");
        }
        let mut map = self.terminals.write().expect("peer terminals lock");
        if map.len() >= MAX_TERMINAL_SESSIONS || map.contains_key(&session_id) {
            return Err("busy");
        }
        let (tx, rx) = mpsc::channel(64);
        map.insert(session_id, TerminalRoute { target: target.into(), generation, tx });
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
    pub async fn deliver_terminal_event(&self, id: &str, target: &str, generation: u64, event: TerminalWsEvent) {
        let route = {
            let map = self.terminals.read().expect("peer terminals lock");
            map.get(id).filter(|r| r.target == target && r.generation == generation).cloned()
        };
        let Some(route) = route else { return };
        let exit = event.kind == "exit";
        // Apply bounded backpressure. Close a stalled browser route explicitly
        // instead of silently dropping bytes and corrupting the terminal.
        let result = tokio::time::timeout(std::time::Duration::from_millis(500), route.tx.send(event)).await;
        if exit || !matches!(result, Ok(Ok(()))) {
            self.remove_terminal(id);
        }
    }

    pub(crate) fn retire_ssh_routes(&self, target: &str, generation: u64) {
        self.terminals.write().expect("peer terminals lock")
            .retain(|_, route| route.target != target || route.generation != generation);
        self.mcp_pending.lock().expect("pending calls").retain(|_, call| {
            !matches!(&call.source, ReplySource::Files { target: id, generation: g }
                | ReplySource::Ssh { target: id, generation: g } if id == target && *g == generation)
        });
    }

    /// 节点断开时通知并关闭该节点下的全部交互终端会话。
    pub fn detach_all_terminals(&self) {
        let drained: Vec<mpsc::Sender<TerminalWsEvent>> = self
            .terminals
            .write()
            .expect("peer terminals lock")
            .drain()
            .map(|(_, route)| route.tx)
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
        if *self.close_tx.borrow() {
            return Err("peer disconnected".into());
        }
        let sent = tokio::time::timeout(std::time::Duration::from_secs(5), self.tx.send(raw)).await;
        match sent {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) => Err("peer disconnected".to_owned()),
            Err(_) => {
                self.force_close();
                Err("peer send queue full".to_owned())
            }
        }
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

    #[tokio::test]
    async fn relay_routes_are_isolated_by_device_and_generation() {
        let (tx, _rx) = mpsc::channel(8);
        let (close_tx, _closed) = watch::channel(false);
        let peer = ConnectedPeer::new(
            "relay".into(), 2, 30, false, false, false, false, true,
            tx, close_tx, Arc::new(Notify::new()),
        );
        let mut term = peer.register_terminal("pty".into(), "a", 9).unwrap();
        let event = || TerminalWsEvent {
            kind: "output".into(), data: "ok".into(), exit_code: None, error: String::new(),
        };
        peer.deliver_terminal_event("pty", "b", 9, event()).await;
        peer.deliver_terminal_event("pty", "a", 8, event()).await;
        assert!(term.try_recv().is_err());
        let source = |target: &str, generation| ReplySource::Ssh {
            target: target.into(), generation,
        };
        let command = peer.register_scoped_pending(
            "cmd".into(), Some("task".into()), source("a", 9),
        ).unwrap();
        let files = peer.register_scoped_pending(
            "file".into(), None, ReplySource::Files { target: "a".into(), generation: 9 },
        ).unwrap();
        let other = peer.register_scoped_pending("other".into(), None, source("b", 9)).unwrap();
        let result = |id: &str| gh_protocol::MCPResult {
            task_id: "task".into(), call_id: id.into(), data: None,
            attachment_id: String::new(), error: String::new(),
        };
        assert!(!peer.complete_scoped_pending(2, result("cmd"), source("b", 9)));
        assert!(!peer.complete_scoped_pending(2, result("cmd"), source("a", 8)));
        peer.retire_ssh_routes("a", 8);
        peer.deliver_terminal_event("pty", "a", 9, event()).await;
        assert_eq!(term.try_recv().unwrap().data, "ok");
        peer.retire_ssh_routes("a", 9);
        assert!(term.is_closed());
        assert!(command.await.is_err());
        assert!(files.await.is_err());
        assert!(peer.complete_scoped_pending(2, result("other"), source("b", 9)));
        assert!(other.await.is_ok());
    }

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
        assert!(peer
            .register_mcp_pending("c-overflow".into())
            .await
            .is_err());

        peer.clear_mcp_pending().await;
        for rx_item in holders {
            assert!(
                rx_item.await.is_err(),
                "cleared pending must wake caller with Err"
            );
        }
    }
}
