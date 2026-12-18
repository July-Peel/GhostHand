//! SSH relay boundary — explicitly enforces Stage 4 C03/C03.4 rule: SSH relays NEVER proxy
//! TCPing or host resource probes on behalf of remote SSH machines.

#[derive(Debug, Clone, Default)]
pub struct SshRelayGuard;

impl SshRelayGuard {
    pub const PROBE_RELAY_PERMITTED: bool = false;
}
