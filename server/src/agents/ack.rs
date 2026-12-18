//! Monotonic reliable sequence (`seq > 0`) deduplication and ACK tracking.

#[derive(Debug, Clone, Default)]
pub struct AckTracker {
    /// Highest contiguous `seq` received from the peer.
    pub peer_ack: u64,
    /// Next outbound reliable sequence number to assign.
    pub next_out_seq: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeqDecision {
    ZeroSeqAllowed,
    AcceptedNext(u64),
    DuplicateIgnored,
    OutOfOrderGap { expected: u64, got: u64 },
}

impl AckTracker {
    pub fn new(initial_peer_ack: u64, initial_out_seq: u64) -> Self {
        Self {
            peer_ack: initial_peer_ack,
            next_out_seq: initial_out_seq,
        }
    }

    pub fn evaluate_inbound(&mut self, seq: u64) -> SeqDecision {
        if seq == 0 {
            return SeqDecision::ZeroSeqAllowed;
        }
        if seq <= self.peer_ack {
            return SeqDecision::DuplicateIgnored;
        }
        if seq == self.peer_ack + 1 {
            self.peer_ack = seq;
            return SeqDecision::AcceptedNext(seq);
        }
        SeqDecision::OutOfOrderGap {
            expected: self.peer_ack + 1,
            got: seq,
        }
    }

    pub fn alloc_outbound_seq(&mut self) -> u64 {
        self.next_out_seq += 1;
        self.next_out_seq
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ack_tracker_deduplicates_and_detects_gaps() {
        let mut t = AckTracker::new(0, 0);
        assert_eq!(t.evaluate_inbound(0), SeqDecision::ZeroSeqAllowed);
        assert_eq!(t.evaluate_inbound(1), SeqDecision::AcceptedNext(1));
        assert_eq!(t.evaluate_inbound(1), SeqDecision::DuplicateIgnored);
        assert_eq!(
            t.evaluate_inbound(3),
            SeqDecision::OutOfOrderGap { expected: 2, got: 3 }
        );
        assert_eq!(t.evaluate_inbound(2), SeqDecision::AcceptedNext(2));
    }
}
