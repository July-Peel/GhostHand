//! Native SSH relay. Reserve each generation synchronously in WSS receive order.
//! Authentication, MCP, PTY and SFTP I/O never hold a manager lock.
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use gh_protocol::{
    clamp_terminal_dimensions, ConnState, Envelope, MessageType, SshConnectPayload,
    SshDisconnectPayload, SshMcpCallPayload, SshMcpResultPayload, SshSessionPhase, SshStatePayload,
    TerminalFrame, E_SSH_DISCONNECTED, E_SSH_HOST_KEY_UNCONFIRMED, E_SSH_KEEPALIVE_TIMEOUT,
    E_SSH_REMOTE_FAILED, TERMINAL_CHUNK_SIZE,
};
use russh::{ChannelMsg, Disconnect};
use serde_json::{value::to_raw_value, Value};
use tokio::sync::{mpsc, oneshot, Semaphore};
use tokio::time::timeout;

use super::ssh_native::{self, ScopedChannel};
use super::ssh_relay_models::{CoreSshRelayManager, Input, Session, Slot, Terminal};
use crate::transport::queue::PriorityOutboundQueue;

const IDLE: Duration = Duration::from_secs(90);

async fn report(out: &PriorityOutboundQueue, state: &SshStatePayload) {
    if let Ok(frame) = Envelope::new(MessageType::SshState, state) {
        if let Ok(raw) = serde_json::to_string(&frame) {
            let _ = out.send_control(raw).await;
        }
    }
}

async fn establish(
    req: &SshConnectPayload,
    state: &mut SshStatePayload,
    slot: &Slot,
) -> Result<Arc<Session>, &'static str> {
    if req.host.is_empty()
        || req.username.is_empty()
        || req.port == 0
        || req.confirm_host_key != !req.host_key_fp.is_empty()
        || (req.confirm_host_key && req.secret.is_empty())
    {
        return Err("E_TOOL_ARGUMENTS");
    }
    let client = ssh_native::authenticate(req, &mut state.host_key_fp).await?;
    let (code, info, _) = ssh_native::exec(&client, "uname -s && uname -m && uname -r", 10)
        .await
        .map_err(|err| match err.as_str() {
            E_SSH_KEEPALIVE_TIMEOUT => E_SSH_KEEPALIVE_TIMEOUT,
            E_SSH_DISCONNECTED => E_SSH_DISCONNECTED,
            _ => E_SSH_REMOTE_FAILED,
        })?;
    let mut lines = info
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .rev();
    let (Some(release), Some(machine), Some(system)) = (lines.next(), lines.next(), lines.next())
    else {
        return Err(E_SSH_REMOTE_FAILED);
    };
    if code != 0
        || release.len() + system.len() > 510
        || machine.len() > 128
        || [system, machine, release]
            .iter()
            .any(|s| s.chars().any(char::is_control))
    {
        return Err(E_SSH_REMOTE_FAILED);
    }
    state.os_version = format!("{system} {release}");
    state.arch = match machine {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        other => other,
    }
    .into();
    // SFTP is optional: shell-only servers must still expose commands and terminals.
    let probe = timeout(Duration::from_secs(4), ssh_native::sftp(&client)).await;
    state.sftp_available = match &probe {
        Ok(Ok(_)) => Some(true),
        Ok(Err(e)) if e == gh_protocol::E_SSH_SFTP_UNAVAILABLE => Some(false),
        _ => None,
    };
    drop(probe);
    if client.is_closed() {
        return Err(E_SSH_DISCONNECTED);
    }
    Ok(Arc::new(Session {
        client,
        stop: slot.stop.clone(),
        os: state.os_version.clone(),
        arch: state.arch.clone(),
        fingerprint: state.host_key_fp.clone(),
        commands: Semaphore::new(4),
        reads: Default::default(),
        writes: Default::default(),
    }))
}

impl CoreSshRelayManager {
    pub fn new() -> Self {
        Self::default()
    }

    fn reserve(&self, id: &str, generation: u64) -> Option<Arc<Slot>> {
        let mut targets = self.targets.lock().expect("SSH targets");
        if id.is_empty()
            || generation == 0
            || targets.get(id).is_some_and(|s| s.generation >= generation)
        {
            return None;
        }
        let slot = Arc::new(Slot {
            generation,
            stop: Default::default(),
            ready: Default::default(),
        });
        if let Some(old) = targets.insert(id.to_owned(), slot.clone()) {
            old.stop.cancel();
        }
        Some(slot)
    }

    fn retire(&self, id: &str, generation: u64) {
        let mut targets = self.targets.lock().expect("SSH targets");
        if targets.get(id).is_some_and(|s| s.generation == generation) {
            if let Some(old) = targets.remove(id) {
                old.stop.cancel();
            }
        }
    }

    pub(crate) fn connect(
        self: &Arc<Self>,
        req: SshConnectPayload,
        out: Arc<PriorityOutboundQueue>,
    ) {
        let Some(slot) = self.reserve(&req.ssh_device_id, req.generation) else {
            return;
        };
        let manager = self.clone();
        tokio::spawn(async move {
            let mut state = SshStatePayload {
                ssh_device_id: req.ssh_device_id.clone(),
                generation: req.generation,
                attempt_id: req.attempt_id.clone(),
                state: ConnState::Offline,
                phase: SshSessionPhase::Failed.as_str().into(),
                host_key_fp: String::new(),
                os_version: String::new(),
                arch: String::new(),
                error: String::new(),
                sftp_available: None,
            };
            let result = tokio::select! {
                biased;
                _ = slot.stop.cancelled() => return,
                res = timeout(Duration::from_secs(30), establish(&req, &mut state, &slot)) =>
                    res.unwrap_or(Err(E_SSH_KEEPALIVE_TIMEOUT)),
            };
            drop(req);
            match result {
                Err(code) => {
                    if code == E_SSH_HOST_KEY_UNCONFIRMED {
                        state.phase = SshSessionPhase::AwaitingHostKey.as_str().into();
                    }
                    state.error = code.into();
                }
                Ok(session) => {
                    if slot.stop.is_cancelled() {
                        return;
                    }
                    let _ = slot.ready.set(session.clone());
                    state.state = ConnState::Online;
                    state.phase = SshSessionPhase::Ready.as_str().into();
                    report(&out, &state).await;
                    loop {
                        tokio::select! {
                            _ = slot.stop.cancelled() => {
                                let _ = timeout(Duration::from_secs(2),
                                    session.client.disconnect(Disconnect::ByApplication, "", "")).await;
                                return;
                            }
                            _ = tokio::time::sleep(Duration::from_secs(1)) => {
                                if session.client.is_closed() { break; }
                                for pool in [&session.reads, &session.writes] {
                                    if let Ok(mut entry) = pool.try_lock() {
                                        if entry.as_ref().is_some_and(|(_, last)| last.elapsed() >= IDLE) {
                                            entry.take();
                                        }
                                    }
                                }
                            }
                        }
                    }
                    state.state = ConnState::Offline;
                    state.phase = SshSessionPhase::Failed.as_str().into();
                    state.error = E_SSH_DISCONNECTED.into();
                    state.sftp_available = None;
                }
            }
            manager.retire(&state.ssh_device_id, state.generation);
            report(&out, &state).await;
        });
    }

    pub(crate) fn disconnect(&self, req: &SshDisconnectPayload) {
        self.retire(&req.ssh_device_id, req.generation);
    }

    pub fn close_all(&self) {
        for (_, slot) in self.targets.lock().expect("SSH targets").drain() {
            slot.stop.cancel();
        }
        self.terminals.lock().expect("SSH terminals").clear();
    }

    fn session(&self, id: &str, generation: u64) -> Result<Arc<Session>, String> {
        self.targets
            .lock()
            .expect("SSH targets")
            .get(id)
            .filter(|s| s.generation == generation && !s.stop.is_cancelled())
            .and_then(|s| s.ready.get())
            .filter(|s| !s.client.is_closed())
            .cloned()
            .ok_or_else(|| E_SSH_DISCONNECTED.to_owned())
    }

    pub async fn handle_mcp_call(&self, call: &SshMcpCallPayload) -> SshMcpResultPayload {
        let result = self.execute_mcp(call).await;
        SshMcpResultPayload {
            call_id: call.call_id.clone(),
            target_device_id: call.target_device_id.clone(),
            generation: call.generation,
            task_id: call.task_id.clone(),
            data: result.as_ref().ok().and_then(|v| to_raw_value(v).ok()),
            error: result.err().unwrap_or_default(),
        }
    }

    async fn execute_mcp(&self, call: &SshMcpCallPayload) -> Result<Value, String> {
        let session = self.session(&call.target_device_id, call.generation)?;
        let Ok(Value::Object(args)) = serde_json::from_str::<Value>(call.arguments.get()) else {
            return Err("E_TOOL_ARGUMENTS".into());
        };
        let secs = if call.timeout_sec == 0 {
            600
        } else {
            call.timeout_sec.min(600)
        };
        let run = async {
            let _permit = session
                .commands
                .acquire()
                .await
                .map_err(|_| E_SSH_DISCONNECTED)?;
            let client = &session.client;
            gh_protocol::ssh_mcp::execute(
                &call.tool_name,
                &args,
                call.approved,
                secs,
                &session.os,
                &session.arch,
                &session.fingerprint,
                |cmd, limit| async move { ssh_native::exec(client, &cmd, limit).await },
            )
            .await
        };
        tokio::select! {
            biased;
            _ = session.stop.cancelled() => Err(E_SSH_DISCONNECTED.into()),
            result = timeout(Duration::from_secs(secs), run) => result.unwrap_or_else(|_| Err(E_SSH_KEEPALIVE_TIMEOUT.into())),
        }
    }

    pub(crate) async fn files(&self, call: &gh_files::Call) -> Result<Value, String> {
        let session = self.session(&call.target, call.generation)?;
        let pool = match call.request.op {
            gh_files::Operation::List | gh_files::Operation::Read => &session.reads,
            _ => &session.writes,
        };
        let run = async {
            let mut entry = pool.lock().await;
            // Taking ownership first means a timeout or partial packet always discards
            // this stream. No read or mutation is silently replayed.
            let mut sftp = match entry.take() {
                Some((sftp, last)) if last.elapsed() < IDLE => sftp,
                _ => ssh_native::sftp(&session.client).await?,
            };
            let result = sftp
                .execute(&call.request)
                .await
                .map_err(|e| e.to_string())?;
            *entry = Some((sftp, Instant::now()));
            Ok(result)
        };
        tokio::select! {
            biased;
            _ = session.stop.cancelled() => Err(E_SSH_DISCONNECTED.into()),
            result = run => result,
        }
    }

    pub(crate) fn open_terminal(
        self: &Arc<Self>,
        frame: &TerminalFrame,
        out: Arc<PriorityOutboundQueue>,
    ) -> Result<(), String> {
        let session = self.session(&frame.target_device_id, frame.generation)?;
        let mut terminals = self.terminals.lock().expect("SSH terminals");
        if frame.session_id.is_empty() || terminals.contains_key(&frame.session_id) {
            return Err("E_TERMINAL_INVALID_SESSION".into());
        }
        if terminals.len() >= gh_protocol::MAX_TERMINAL_SESSIONS {
            return Err("E_TERMINAL_LIMIT".into());
        }
        let (sender, receiver) = mpsc::channel(64);
        let (finish, finished) = oneshot::channel();
        terminals.insert(
            frame.session_id.clone(),
            Terminal {
                target: frame.target_device_id.clone(),
                generation: frame.generation,
                sender,
                finish: Some(finish),
            },
        );
        let frame = frame.clone();
        let relay = self.clone();
        tokio::spawn(async move {
            let result = tokio::select! {
                biased;
                _ = session.stop.cancelled() => Err(E_SSH_DISCONNECTED),
                reason = finished => Err(reason.unwrap_or(E_SSH_DISCONNECTED)),
                result = terminal_io(&session, &frame, receiver, &out) => result,
            };
            relay
                .terminals
                .lock()
                .expect("SSH terminals")
                .remove(&frame.session_id);
            let (code, error) = match result {
                Ok(code) => (code, ""),
                Err(reason) => (None, reason),
            };
            super::terminal::send_terminal_exit_for(
                &out,
                &frame.session_id,
                &frame.target_device_id,
                frame.generation,
                code,
                error,
            )
            .await;
        });
        Ok(())
    }

    fn input(&self, frame: &TerminalFrame, input: Input) -> Result<(), String> {
        let mut terminals = self.terminals.lock().expect("SSH terminals");
        let term = terminals
            .get_mut(&frame.session_id)
            .ok_or("E_TERMINAL_NOT_FOUND")?;
        if term.target != frame.target_device_id || term.generation != frame.generation {
            return Err(E_SSH_DISCONNECTED.into());
        }
        // Never block the WSS heartbeat behind an unresponsive terminal.
        if term.sender.try_send(input).is_err() {
            // The PTY worker emits the only exit frame, after queued output.
            if let Some(finish) = term.finish.take() {
                let _ = finish.send("E_TERMINAL_BACKPRESSURE");
            }
        }
        Ok(())
    }

    pub(crate) fn write_terminal_input(&self, frame: &TerminalFrame) -> Result<(), String> {
        let data = STANDARD
            .decode(&frame.data)
            .map_err(|_| "E_TOOL_ARGUMENTS")?;
        if data.len() > TERMINAL_CHUNK_SIZE {
            return Err("E_TOOL_ARGUMENTS".into());
        }
        self.input(frame, Input::Data(data))
    }

    pub(crate) fn resize_terminal(&self, frame: &TerminalFrame) -> Result<(), String> {
        let (cols, rows) = clamp_terminal_dimensions(frame.cols, frame.rows);
        self.input(frame, Input::Resize(cols as u32, rows as u32))
    }

    pub(crate) fn close_terminal(&self, frame: &TerminalFrame) {
        let mut terminals = self.terminals.lock().expect("SSH terminals");
        if let Some(term) = terminals.get_mut(&frame.session_id) {
            if term.target == frame.target_device_id && term.generation == frame.generation {
                if let Some(finish) = term.finish.take() {
                    let _ = finish.send("");
                }
            }
        }
    }
}

async fn terminal_io(
    session: &Session,
    frame: &TerminalFrame,
    mut input: mpsc::Receiver<Input>,
    out: &PriorityOutboundQueue,
) -> Result<Option<i32>, &'static str> {
    let (cols, rows) = clamp_terminal_dimensions(frame.cols, frame.rows);
    let mut scoped = timeout(Duration::from_secs(12), async {
        let mut scoped = ScopedChannel::open(&session.client).await?;
        scoped
            .channel()
            .request_pty(true, "xterm-256color", cols as u32, rows as u32, 0, 0, &[])
            .await
            .map_err(|_| E_SSH_DISCONNECTED)?;
        scoped.accepted().await?;
        match frame.shell {
            Some(gh_protocol::TerminalShell::Powershell) => {
                scoped.channel().exec(true, "exec pwsh -i").await
            }
            _ => scoped.channel().request_shell(true).await,
        }
        .map_err(|_| E_SSH_DISCONNECTED)?;
        scoped.accepted().await?;
        Ok::<_, &'static str>(scoped)
    })
    .await
    .map_err(|_| E_SSH_KEEPALIVE_TIMEOUT)??;
    let channel = scoped.channel();
    let mut status = None;
    loop {
        tokio::select! {
            action = input.recv() => match action {
                Some(event) => timeout(Duration::from_secs(10), async {
                    match event {
                        Input::Data(bytes) => channel.data_bytes(bytes).await,
                        Input::Resize(cols, rows) => channel.window_change(cols, rows, 0, 0).await,
                    }
                }).await.map_err(|_| "E_TERMINAL_BACKPRESSURE")?.map_err(|_| E_SSH_DISCONNECTED)?,
                None => break,
            },
            msg = channel.wait() => match msg {
                Some(ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. }) => {
                    for chunk in data.chunks(TERMINAL_CHUNK_SIZE) {
                        let output = TerminalFrame {
                            data: STANDARD.encode(chunk), shell: None, cols: 0, rows: 0,
                            ..frame.clone()
                        };
                        let env = Envelope::new(MessageType::TerminalOutput, &output).map_err(|_| E_SSH_REMOTE_FAILED)?;
                        let raw = serde_json::to_string(&env).map_err(|_| E_SSH_REMOTE_FAILED)?;
                        out.send_normal(raw).await.map_err(|_| E_SSH_DISCONNECTED)?;
                    }
                }
                Some(ChannelMsg::ExitStatus { exit_status }) => status = Some(exit_status as i32),
                Some(ChannelMsg::ExitSignal { .. }) => status = Some(-1),
                Some(ChannelMsg::Close) | None => break,
                _ => {}
            }
        }
    }
    Ok(status)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_attempts_cannot_reinstall_or_close_a_newer_session() {
        let mgr = CoreSshRelayManager::new();
        let old = mgr.reserve("a", 1).unwrap();
        let other = mgr.reserve("b", 1).unwrap();
        let current = mgr.reserve("a", 2).unwrap();
        assert!(old.stop.is_cancelled());
        assert!(mgr.reserve("a", 1).is_none());
        mgr.retire("a", 1);
        assert!(!current.stop.is_cancelled());
        mgr.disconnect(&SshDisconnectPayload {
            ssh_device_id: "a".into(),
            generation: 2,
        });
        assert!(current.stop.is_cancelled());
        assert!(!other.stop.is_cancelled());
        mgr.close_all();
        assert!(other.stop.is_cancelled());
    }

    #[tokio::test]
    async fn missing_session_preserves_call_scope_in_error_reply() {
        let call: SshMcpCallPayload = serde_json::from_value(serde_json::json!({
            "target_device_id":"target", "generation":15, "task_id":"task", "call_id":"call",
            "tool_name":gh_protocol::TOOL_STATUS,"arguments":{}
        }))
        .unwrap();
        let res = CoreSshRelayManager::new().handle_mcp_call(&call).await;
        assert_eq!(res.generation, 15);
        assert_eq!(res.target_device_id, "target");
        assert_eq!(res.error, E_SSH_DISCONNECTED);
    }
}
