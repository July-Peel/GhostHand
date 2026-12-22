//! In-memory reliable message journal & task journal matching Go `journal.go` / `task_journal.go`
//! (Stage 4 C01: cross-process restarts always reconcile via `fresh=true`, never assuming disk WAL).

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

use gh_protocol::Envelope;
use serde::{Deserialize, Serialize};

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
        if self.next_out_seq >= i64::MAX as u64 {
            return Err("reliable sequence exhausted");
        }
        self.next_out_seq += 1;
        env.seq = self.next_out_seq;
        env.ack = self.peer_ack;
        self.outbox.push_back((env.seq, env.clone()));
        Ok(env)
    }

    /// Compatibility entry point with explicit backpressure.
    pub fn alloc_reliable(&mut self, env: Envelope) -> Result<Envelope, &'static str> {
        self.try_alloc_reliable(env)
    }

    pub fn ack_from_peer(&mut self, ack: u64) {
        if ack <= self.outbound_ack || ack > self.next_out_seq {
            return;
        }
        self.outbound_ack = ack;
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
        let mut seen = std::collections::HashSet::new();
        self.outbox
            .iter()
            .filter(|(_, e)| e.msg_type == gh_protocol::MessageType::TaskResult)
            .filter_map(|(_, e)| {
                e.parse_payload::<gh_protocol::TaskRef>()
                    .ok()
                    .map(|t| t.task_id)
            })
            .filter(|id| seen.insert(id.clone()))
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
        if env.seq <= self.peer_ack || env.seq > i64::MAX as u64 {
            return false;
        }
        if env.seq != self.peer_ack + 1 {
            // 出现乱序缺口，不推进 peer_ack，等待重传补齐。
            return false;
        }
        self.peer_ack = env.seq;
        // A replay at a fresh sequence still occupies a slot but must not run twice.
        if self.seen_ids.iter().any(|id| id == &env.id) {
            return false;
        }
        self.seen_ids.push_back(env.id.clone());
        while self.seen_ids.len() > MAX_INBOX_IDS {
            self.seen_ids.pop_front();
        }
        true
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UploadStage {
    Requested,
    Ticketed,
    Uploading,
    Committed,
    Failed,
    Cancelled,
}

impl UploadStage {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Requested => "requested",
            Self::Ticketed => "ticketed",
            Self::Uploading => "uploading",
            Self::Committed => "committed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Committed | Self::Failed | Self::Cancelled)
    }
}

impl Default for UploadStage {
    fn default() -> Self {
        Self::Requested
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskJournalEntry {
    pub task_id: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub step_index: i32,
    #[serde(default)]
    pub uncertain_external_action: bool,
    #[serde(default)]
    pub upload_stage: Option<UploadStage>,
    #[serde(default)]
    pub upload_id: String,
    #[serde(default)]
    pub attachment_id: String,
    #[serde(default)]
    pub upload_error: String,
    #[serde(default)]
    pub updated_at: i64,
}

impl TaskJournalEntry {
    pub fn new(task_id: impl Into<String>, state: impl Into<String>, step_index: i32) -> Self {
        Self {
            task_id: task_id.into(),
            state: state.into(),
            step_index,
            uncertain_external_action: false,
            upload_stage: None,
            upload_id: String::new(),
            attachment_id: String::new(),
            upload_error: String::new(),
            updated_at: gh_protocol::now_unix_ms(),
        }
    }
}

#[derive(Debug, Default)]
pub struct TaskJournal {
    entries: HashMap<String, TaskJournalEntry>,
    path: Option<PathBuf>,
}

impl TaskJournal {
    /// 在指定运行目录中打开任务日志，并加载上次进程遗留的未完成任务与上传阶段。
    pub fn open(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let entries = fs::read(&path)
            .ok()
            .and_then(|raw| serde_json::from_slice::<Vec<TaskJournalEntry>>(&raw).ok())
            .unwrap_or_default()
            .into_iter()
            .map(|entry| (entry.task_id.clone(), entry))
            .collect();
        Self {
            entries,
            path: Some(path),
        }
    }

    /// 返回默认任务日志路径：优先 `GH_LAUNCHER_ROOT/runtime/task_journal.json`，否则使用 Core 音频运行目录。
    pub fn default_path(audio_root: &Path) -> PathBuf {
        if let Ok(root) = std::env::var("GH_LAUNCHER_ROOT") {
            if !root.trim().is_empty() {
                return PathBuf::from(root)
                    .join("runtime")
                    .join("task_journal.json");
            }
        }
        audio_root.join("task_journal.json")
    }

    pub fn record(&mut self, entry: TaskJournalEntry) {
        self.entries.insert(entry.task_id.clone(), entry);
        self.persist();
    }

    pub fn mark_uncertain(&mut self, task_id: &str) {
        let entry = self.entries.entry(task_id.to_owned())
            .or_insert_with(|| TaskJournalEntry::new(task_id, "unknown", 0));
        entry.uncertain_external_action = true;
        entry.state = "unknown".to_owned();
        entry.updated_at = gh_protocol::now_unix_ms();
        self.persist();
    }

    pub fn remove(&mut self, task_id: &str) {
        self.entries.remove(task_id);
        self.persist();
    }

    pub fn list(&self) -> Vec<TaskJournalEntry> {
        self.entries.values().cloned().collect()
    }

    pub fn get(&self, task_id: &str) -> Option<&TaskJournalEntry> {
        self.entries.get(task_id)
    }

    /// 记录上传阶段，并拒绝任何从终态回退到非终态的迟到转换。
    pub fn set_upload_stage(&mut self, task_id: &str, stage: UploadStage, upload_id: &str) -> bool {
        let Some(entry) = self.entries.get_mut(task_id) else {
            return false;
        };
        if !upload_id.is_empty() && !entry.upload_id.is_empty() && entry.upload_id != upload_id {
            return false;
        }
        if let Some(current) = entry.upload_stage.as_ref() {
            if current.is_terminal() {
                return *current == stage;
            }
            if *current == UploadStage::Uploading
                && matches!(stage, UploadStage::Requested | UploadStage::Ticketed)
                || *current == UploadStage::Ticketed && stage == UploadStage::Requested
            {
                return false;
            }
        }
        entry.upload_stage = Some(stage);
        if !upload_id.is_empty() {
            entry.upload_id = upload_id.to_owned();
        }
        entry.updated_at = gh_protocol::now_unix_ms();
        self.persist();
        true
    }

    /// 将任务标记为已成功上传并保存控制器附件 ID。
    pub fn mark_upload_committed(&mut self, task_id: &str, attachment_id: &str) -> bool {
        let Some(entry) = self.entries.get_mut(task_id) else {
            return false;
        };
        if attachment_id.trim().is_empty() || entry.uncertain_external_action {
            return false;
        }
        if entry
            .upload_stage
            .as_ref()
            .is_some_and(UploadStage::is_terminal)
        {
            return entry.upload_stage == Some(UploadStage::Committed)
                && entry.attachment_id == attachment_id;
        }
        entry.upload_stage = Some(UploadStage::Committed);
        entry.attachment_id = attachment_id.to_owned();
        entry.state = "succeeded".to_owned();
        entry.updated_at = gh_protocol::now_unix_ms();
        self.persist();
        true
    }

    /// 将上传标记为失败并保留本代 upload_id，供审计和迟到结果校验。
    pub fn mark_upload_failed(&mut self, task_id: &str, error: &str) {
        if let Some(entry) = self.entries.get_mut(task_id) {
            if entry
                .upload_stage
                .as_ref()
                .is_some_and(UploadStage::is_terminal)
            {
                return;
            }
            entry.upload_stage = Some(UploadStage::Failed);
            entry.state = "failed".to_owned();
            entry.upload_error = if error.starts_with("E_")
                && error.len() <= 80
                && error
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            {
                error.to_owned()
            } else {
                "E_UPLOAD".into()
            };
            entry.updated_at = gh_protocol::now_unix_ms();
        }
        self.persist();
    }

    /// 取消任务上传，阻止之后到达的截图结果把任务重新标记为成功。
    pub fn cancel_upload(&mut self, task_id: &str) {
        if let Some(entry) = self.entries.get_mut(task_id) {
            if entry
                .upload_stage
                .as_ref()
                .is_some_and(UploadStage::is_terminal)
            {
                return;
            }
            entry.upload_stage = Some(UploadStage::Cancelled);
            entry.state = "cancelled".to_owned();
            entry.updated_at = gh_protocol::now_unix_ms();
        }
        self.persist();
    }

    /// 启动恢复：对进程重启时处于中间上传阶段的任务标记为不确定，避免盲目重复上传。
    pub fn recover_interrupted_uploads(&mut self) -> Vec<TaskJournalEntry> {
        let mut recovered = Vec::new();
        for entry in self.entries.values_mut() {
            if matches!(
                entry.upload_stage,
                Some(UploadStage::Requested | UploadStage::Ticketed | UploadStage::Uploading)
            ) {
                entry.upload_stage = Some(UploadStage::Failed);
                entry.state = "unknown".to_owned();
                entry.uncertain_external_action = true;
                entry.upload_error = "interrupted".to_owned();
                entry.updated_at = gh_protocol::now_unix_ms();
                recovered.push(entry.clone());
            }
        }
        if !recovered.is_empty() {
            self.persist();
        }
        recovered
    }

    fn persist(&self) {
        let Some(path) = self.path.as_ref() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let mut rows: Vec<&TaskJournalEntry> = self.entries.values().collect();
        rows.sort_by(|a, b| a.task_id.cmp(&b.task_id));
        let Ok(raw) = serde_json::to_vec_pretty(&rows) else {
            return;
        };
        let tmp = path.with_extension(format!("json.{}.tmp", gh_protocol::new_id()));
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let Ok(mut file) = options.open(&tmp) else {
            tracing::warn!("could not open task journal temporary file");
            return;
        };
        let persisted = std::io::Write::write_all(&mut file, &raw).and_then(|_| file.sync_all());
        drop(file);
        if let Err(error) = persisted.and_then(|_| fs::rename(&tmp, path)) {
            let _ = fs::remove_file(&tmp);
            tracing::error!(%error, "could not replace task journal");
        }
    }
}
