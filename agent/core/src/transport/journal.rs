//! In-memory reliable message journal & task journal matching Go `journal.go` / `task_journal.go`
//! (Stage 4 C01: cross-process restarts always reconcile via `fresh=true`, never assuming disk WAL).

use std::collections::{HashMap, VecDeque};

use gh_protocol::Envelope;

const MAX_OUTBOX_ENTRIES: usize = 256;
const MAX_INBOX_IDS: usize = 512;

#[derive(Debug, Default)]
pub struct ConnectionJournal {
    pub next_out_seq: u64,
    pub outbound_ack: u64,
    pub(crate) welcomed: bool,
    pub peer_ack: u64,
    outbox: VecDeque<(u64, Envelope)>,
    seen_ids: VecDeque<String>,
}

impl ConnectionJournal {
    pub fn new() -> Self {
        Self::default()
    }

    /// 检查可靠外发队列是否已达到容量上限。
    pub fn is_outbox_full(&self) -> bool {
        self.outbox.len() >= MAX_OUTBOX_ENTRIES
    }

    /// 返回当前等待对端确认的可靠外发帧数量。
    pub fn outbox_len(&self) -> usize {
        self.outbox.len()
    }

    /// 校验服务端 `welcome.last_ack` 是否处于 `[outbound_ack, next_out_seq]` 合法下界与上界之间。
    pub fn validate_welcome_ack(&self, last_ack: u64) -> Result<(), &'static str> {
        if last_ack > self.next_out_seq || last_ack < self.outbound_ack {
            return Err("invalid controller acknowledgement bounds");
        }
        Ok(())
    }

    /// 尝试分配下一个可靠外发序号；队列满时返回 `Err` 实施背压，绝不静默丢弃未确认帧。
    pub fn try_alloc_reliable(&mut self, mut env: Envelope) -> Result<Envelope, &'static str> {
        if self.outbox.len() >= MAX_OUTBOX_ENTRIES {
            return Err("reliable outbox queue is full");
        }
        self.next_out_seq += 1;
        env.seq = self.next_out_seq;
        env.ack = self.peer_ack;
        self.outbox.push_back((env.seq, env.clone()));
        Ok(env)
    }

    /// 分配可靠外发序号；若达软上限，优先保留已完成的 `TaskResult` 与 `OperationResult` 帧而非盲目移除最早条目。
    pub fn alloc_reliable(&mut self, mut env: Envelope) -> Envelope {
        self.next_out_seq += 1;
        env.seq = self.next_out_seq;
        env.ack = self.peer_ack;
        if self.outbox.len() >= MAX_OUTBOX_ENTRIES {
            if let Some(pos) = self.outbox.iter().position(|(_, e)| {
                !matches!(
                    e.msg_type,
                    gh_protocol::MessageType::TaskResult
                        | gh_protocol::MessageType::OperationResult
                        | gh_protocol::MessageType::AgentUpdateResult
                )
            }) {
                self.outbox.remove(pos);
            }
        }
        self.outbox.push_back((env.seq, env.clone()));
        env
    }

    pub fn ack_from_peer(&mut self, ack: u64) {
        if ack > self.outbound_ack {
            self.outbound_ack = ack;
        }
        while self.outbox.front().is_some_and(|(seq, _)| *seq <= ack) {
            self.outbox.pop_front();
        }
    }

    /// 在收到 `1008`/`E_AUTH` 需要重新配对时重置同进程内存日志。
    pub fn reset_for_fresh_session(&mut self) {
        self.next_out_seq = 0;
        self.outbound_ack = 0;
        self.welcomed = false;
        self.peer_ack = 0;
        self.outbox.clear();
        self.seen_ids.clear();
    }

    pub fn pending_results(&self) -> Vec<String> {
        self.outbox
            .iter()
            .filter(|(_, e)| e.msg_type == gh_protocol::MessageType::TaskResult)
            .filter_map(|(_, e)| {
                e.parse_payload::<gh_protocol::TaskRef>()
                    .ok()
                    .map(|t| t.task_id)
            })
            .collect()
    }

    pub fn unacked_after(&self, last_ack: u64) -> Vec<Envelope> {
        self.outbox
            .iter()
            .filter(|(seq, _)| *seq > last_ack)
            .map(|(_, env)| env.clone())
            .collect()
    }

    /// 严格按连续序号接收服务端可靠消息：重复或乱序缺口均拒绝，不越过缺失序号推进 ACK（A3 修复）。
    pub fn accept_inbound(&mut self, env: &Envelope) -> bool {
        if env.seq == 0 {
            return true;
        }
        if env.seq <= self.peer_ack || self.seen_ids.iter().any(|id| id == &env.id) {
            return false;
        }
        if env.seq != self.peer_ack + 1 {
            // 出现乱序缺口，不推进 peer_ack，等待重传补齐。
            return false;
        }
        self.peer_ack = env.seq;
        self.seen_ids.push_back(env.id.clone());
        while self.seen_ids.len() > MAX_INBOX_IDS {
            self.seen_ids.pop_front();
        }
        true
    }
}

#[derive(Debug, Clone)]
pub struct TaskJournalEntry {
    pub task_id: String,
    pub state: String,
    pub step_index: i32,
    pub uncertain_external_action: bool,
}

#[derive(Debug, Default)]
pub struct TaskJournal {
    entries: HashMap<String, TaskJournalEntry>,
}

impl TaskJournal {
    pub fn record(&mut self, entry: TaskJournalEntry) {
        self.entries.insert(entry.task_id.clone(), entry);
    }

    pub fn mark_uncertain(&mut self, task_id: &str) {
        if let Some(e) = self.entries.get_mut(task_id) {
            e.uncertain_external_action = true;
            e.state = "unknown".to_owned();
        }
    }

    pub fn remove(&mut self, task_id: &str) {
        self.entries.remove(task_id);
    }

    pub fn list(&self) -> Vec<TaskJournalEntry> {
        self.entries.values().cloned().collect()
    }
}
