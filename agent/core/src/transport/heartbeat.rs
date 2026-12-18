//! Heartbeat interval negotiation and Android screen-off power-saving policy (Stage 4 C04).

use std::time::Duration;

#[derive(Debug, Clone, Copy)]
pub struct HeartbeatPolicy {
    pub active_sec: i32,
    pub max_sec: i32,
    pub screen_off: bool,
    pub charging: bool,
}

impl Default for HeartbeatPolicy {
    fn default() -> Self {
        Self {
            active_sec: 30,
            max_sec: 180,
            screen_off: false,
            charging: true,
        }
    }
}

impl HeartbeatPolicy {
    pub fn effective_ping_interval(&self) -> Duration {
        let sec = if self.screen_off && !self.charging {
            self.active_sec.max(90).min(self.max_sec)
        } else {
            self.active_sec.clamp(15, self.max_sec)
        };
        Duration::from_secs(sec as u64)
    }

    /// Compute Android screen-off battery-saving effective TCPing interval (120–240s floor,
    /// NEVER shorter than user's configured `configured_ms`, Stage 4 C04).
    pub fn effective_tcping_interval_ms(&self, configured_ms: u32, is_android: bool) -> u32 {
        if is_android && self.screen_off && !self.charging {
            configured_ms.max(120_000).min(3_600_000)
        } else {
            configured_ms
        }
    }
}
