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
            active_sec: 50,
            max_sec: 270,
            screen_off: false,
            charging: true,
        }
    }
}

impl HeartbeatPolicy {
    pub fn effective_ping_interval(&self) -> Duration {
        self.ping_interval_after(0)
    }

    pub(crate) fn ping_interval_after(&self, stable: u8) -> Duration {
        let cap = self.max_sec.clamp(15, 270);
        let seconds = if self.screen_off && !self.charging {
            let relaxed = match stable {
                0..=2 => 120,
                3..=5 => 180,
                _ => 240,
            };
            self.active_sec.max(relaxed).min(cap)
        } else {
            self.active_sec.clamp(15, cap)
        };
        Duration::from_secs(seconds as u64)
    }

    /// Compute Android screen-off battery-saving effective TCPing interval (120–240s floor,
    /// NEVER shorter than user's configured `configured_ms`, Stage 4 C04).
    pub fn effective_tcping_interval_ms(&self, configured_ms: u32, is_android: bool) -> u32 {
        if is_android && self.screen_off && !self.charging {
            configured_ms.max(120_000)
        } else {
            configured_ms
        }
    }
}
