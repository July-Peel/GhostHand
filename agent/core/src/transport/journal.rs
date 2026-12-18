//! In-memory reliable message journal & task journal matching Go `journal.go` / `task_journal.go`
//! (Stage 4 C01: cross-process restarts always reconcile via `fresh=true`, never assuming disk WAL).

use std::collections::{HashMap, VecDeque};

use gh_protocol::Envelope;

const MAX_OUTBOX_ENTRIES: usize = 256;
const MAX_INBOX_IDS: usize = 512;

#[derive(Debug, Default)]
pub struct ConnectionJournal {
    pub next_out_seq: u64,
    pub peer_ack: u64,
    outbox: VecDeque<(u64, Envelope)>,
    seen_ids: VecDeque<String>,
}

impl ConnectionJournal {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn alloc_reliable(&mut self, mut env: Envelope) -> Envelope {
        self.next_out_seq += 1;
        env.seq = self.next_out_seq;
        env.ack = self.peer_ack;
        self.outbox.push_back((env.seq, env.clone()));
        while self.outbox.len() > MAX_OUTBOX_ENTRIES {
            self.outbox.pop_front();
        }
        env
    }

    pub fn ack_from_peer(&mut self, ack: u64) {
        while self.outbox.front().is_some_and(|(seq, _)| *seq <= ack) {
            self.outbox.pop_front();
        }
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
