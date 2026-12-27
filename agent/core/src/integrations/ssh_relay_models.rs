//! One relay manager per controller WebSocket. A slot exists before any network I/O.
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use tokio::sync::{mpsc, oneshot, Mutex as AsyncMutex, Semaphore};
use tokio_util::sync::CancellationToken;

use super::ssh_native::SshClient;

#[derive(Default)]
pub struct CoreSshRelayManager {
    pub(super) targets: Mutex<HashMap<String, Arc<Slot>>>,
    pub(super) terminals: Mutex<HashMap<String, Terminal>>,
}

pub(super) struct Slot {
    pub generation: u64,
    pub stop: CancellationToken,
    pub ready: OnceLock<Arc<Session>>,
}

pub(super) type SftpSlot = AsyncMutex<Option<(gh_files::RemoteSession, Instant)>>;

pub(super) struct Session {
    pub client: SshClient,
    pub stop: CancellationToken,
    pub os: String,
    pub arch: String,
    pub fingerprint: String,
    pub commands: Semaphore,
    // Keep browsing independent of slow mutations. Each stream has one owner at a time.
    pub reads: SftpSlot,
    pub writes: SftpSlot,
}

pub(super) enum Input {
    Data(Vec<u8>),
    Resize(u32, u32),
}

pub(super) struct Terminal {
    pub target: String,
    pub generation: u64,
    pub sender: mpsc::Sender<Input>,
    pub finish: Option<oneshot::Sender<&'static str>>,
}
