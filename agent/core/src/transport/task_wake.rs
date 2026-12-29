//! One timed kernel wake lock per Android connection, shared by concurrent tools.
//! Never wakes the display or changes the heartbeat schedule.

use crate::platform::android::{acquire_wake_lock, release_wake_lock};
use std::time::Duration;
use tokio::time::Instant;

const NAME: &str = "ghosthand_task";
const LEASE: Duration = Duration::from_secs(30);
const RENEW: Duration = Duration::from_secs(10);
const REPLY_GRACE: Duration = Duration::from_secs(5);

// A single exclusive updater can outlive a WSS connection. Keep its finite
// lease with the future, including cancellation, instead of the socket.
pub(super) async fn with_update_wake<F: std::future::Future>(
    android: bool,
    update: F,
) -> F::Output {
    if !android {
        return update.await;
    }
    const UPDATE: &str = "ghosthand_update";
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            release_wake_lock(UPDATE);
        }
    }
    let _guard = Guard;
    tokio::pin!(update);
    loop {
        let _ = acquire_wake_lock(UPDATE, LEASE);
        tokio::select! {
            result = &mut update => return result,
            _ = tokio::time::sleep(RENEW) => {}
        }
    }
}

pub(super) struct TaskWake {
    android: bool,
    renew_at: Option<Instant>,
    reply: Option<(u64, Instant)>,
    held: bool,
    warned: bool,
}

impl TaskWake {
    pub(super) fn new(android: bool) -> Self {
        Self {
            android,
            renew_at: None,
            reply: None,
            held: false,
            warned: false,
        }
    }

    pub(super) fn begin(&mut self) {
        if self.android {
            self.reply = None;
            self.renew(Instant::now());
        }
    }

    fn renew(&mut self, now: Instant) {
        if self.renew_at.is_some_and(|at| now < at) {
            return;
        }
        self.renew_at = Some(now + RENEW);
        // A missing alarm timer does not imply that /sys/power/wake_lock is unusable.
        match acquire_wake_lock(NAME, LEASE) {
            Ok(()) => self.held = true,
            Err(error) if !self.warned => {
                self.warned = true;
                tracing::warn!(%error, "Android task wake lock unavailable");
            }
            Err(_) => {}
        }
    }

    pub(super) fn sync(&mut self, busy: bool, sent: u64, ack: u64) {
        if !self.android {
            return;
        }
        if busy {
            self.begin();
        } else if self.renew_at.is_some() && self.reply_done(sent, ack, Instant::now()) {
            self.release();
        }
    }

    // send_reply only queues the frame. Wait for its cumulative ACK, but never
    // extend the grace window for unrelated traffic or an unresponsive peer.
    fn reply_done(&mut self, sent: u64, ack: u64, now: Instant) -> bool {
        let &(seq, until) = &*self.reply.get_or_insert((sent, now + REPLY_GRACE));
        ack >= seq || now >= until
    }

    pub(super) async fn timer(&self) {
        match self.reply.map(|(_, until)| until).or(self.renew_at) {
            Some(at) => tokio::time::sleep_until(at).await,
            None => std::future::pending().await,
        }
    }

    fn release(&mut self) {
        if self.held {
            release_wake_lock(NAME);
        }
        self.held = false;
        self.renew_at = None;
        self.reply = None;
    }
}

impl Drop for TaskWake {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_result_waits_for_its_ack_only() {
        let mut wake = TaskWake::new(true);
        let now = Instant::now();
        assert!(!wake.reply_done(8, 7, now));
        assert!(wake.reply_done(10, 8, now));
    }

    #[test]
    fn missing_ack_has_a_fixed_deadline() {
        let mut wake = TaskWake::new(true);
        let now = Instant::now();
        assert!(!wake.reply_done(8, 7, now));
        assert!(wake.reply_done(10, 7, now + REPLY_GRACE));
    }

    #[test]
    fn concurrent_work_supersedes_the_previous_reply() {
        let mut wake = TaskWake::new(true);
        // Model a lease that has just been acquired, without accessing sysfs.
        wake.renew_at = Some(Instant::now() + RENEW);
        wake.sync(false, 8, 7);
        wake.sync(true, 9, 8);
        assert!(wake.reply.is_none());
        assert!(wake.renew_at.is_some());
        wake.sync(false, 10, 9);
        assert!(wake.reply.is_some());
        wake.sync(false, 10, 10);
        assert!(wake.renew_at.is_none());
    }

    #[test]
    fn idle_or_non_android_never_arms_a_timer() {
        let mut idle = TaskWake::new(true);
        idle.sync(false, 1, 0);
        assert!(idle.renew_at.is_none());
        let mut other = TaskWake::new(false);
        other.begin();
        other.sync(true, 1, 0);
        assert!(other.renew_at.is_none());
    }
}
