use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Attempts {
    // All sources share the same single administrator.
    recent: VecDeque<Instant>,
    sources: HashMap<String, Source>,
}

struct Source {
    count: u32,
    next: Instant,
    expires: Instant,
}

impl Attempts {
    // Charge before dispatch so concurrent and cancelled requests cannot skip throttling.
    pub fn reserve(&mut self, ip: &str, now: Instant) -> Result<u32, u64> {
        self.recent
            .retain(|at| now.duration_since(*at).as_secs() < 60);
        if self.recent.len() >= 30 {
            return Err(60 - now.duration_since(self.recent[0]).as_secs());
        }
        self.sources.retain(|_, entry| entry.expires > now);
        let source = self.sources.entry(ip.to_owned()).or_insert(Source {
            count: 0,
            next: now,
            expires: now,
        });
        if source.next > now {
            return Err((source.next - now).as_secs() + 1);
        }
        self.recent.push_back(now);
        source.count += 1;
        let cooldown = match source.count {
            1..=3 => 0,
            4 => 2,
            5 => 5,
            6..=10 => 60,
            11..=20 => 1800,
            _ => 3600,
        };
        source.next = now + Duration::from_secs(cooldown);
        source.expires = source.next + Duration::from_secs(900);
        Ok(source.count)
    }

    pub fn success(&mut self, ip: &str) {
        self.sources.remove(ip);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn limits_sources_and_shared_administrator() {
        let mut a = Attempts::default();
        let now = Instant::now();
        for _ in 0..4 {
            a.reserve("one", now).unwrap();
        }
        assert!(a.reserve("one", now).is_err());
        a.success("one");
        for i in 0..26 {
            a.reserve(&i.to_string(), now).unwrap();
        }
        assert!(a.reserve("new", now).is_err());
        assert!(a.reserve("new", now + Duration::from_secs(61)).is_ok());
    }
}
