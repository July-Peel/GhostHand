//! 已连接 Agent 节点句柄：包含有界发送通道、协商能力标志与主动断连信号（T3 修复）。

use gh_protocol::{Envelope, MessageType};
use serde::Serialize;
use tokio::sync::{mpsc, watch};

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
    tx: mpsc::Sender<String>,
    close_tx: watch::Sender<bool>,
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
        tx: mpsc::Sender<String>,
        close_tx: watch::Sender<bool>,
    ) -> Self {
        Self {
            device_id,
            conn_gen,
            heartbeat_sec,
            probe_v1,
            host_v1,
            music_jobs_v1,
            music_download_manage,
            tx,
            close_tx,
        }
    }

    /// 主动触发当前连接关闭（撤销、删设备或同设备新连接顶替旧连接时调用，T3 修复）。
    pub fn force_close(&self) {
        let _ = self.close_tx.send(true);
    }

    /// 发送序列化后的协议信封。
    pub async fn send_envelope(&self, env: &Envelope) -> Result<(), String> {
        let raw = serde_json::to_string(env).map_err(|e| e.to_string())?;
        self.tx.send(raw).await.map_err(|_| "peer disconnected".to_owned())
    }

    /// 发送 `seq = 0` 控制或扩展帧。
    pub async fn send_zero_seq<T: Serialize>(&self, msg_type: MessageType, payload: &T) -> Result<(), String> {
        let env = Envelope::new(msg_type, payload).map_err(|e| e.to_string())?;
        self.send_envelope(&env).await
    }
}
