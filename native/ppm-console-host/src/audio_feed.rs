//! Opus packets from the worker, numbered in order, waiting for the session to send them. Only the
//! last second is kept: sound that late is no use to anyone listening along.

use std::collections::VecDeque;

/// 50 packets of 20 ms.
pub const MAX_PACKETS: usize = 50;

#[derive(Default)]
pub struct AudioFeed {
    packets: VecDeque<(u64, Vec<u8>)>,
    last: u64,
}

impl AudioFeed {
    /// Adds a packet and returns its number.
    pub fn push(&mut self, packet: Vec<u8>) -> u64 {
        self.last += 1;
        self.packets.push_back((self.last, packet));
        while self.packets.len() > MAX_PACKETS {
            self.packets.pop_front();
        }
        self.last
    }

    /// Number of the newest packet (0 before the first).
    pub fn last(&self) -> u64 {
        self.last
    }

    /// The packets after number `seen`, oldest first.
    pub fn since(&self, seen: u64) -> Vec<(u64, Vec<u8>)> {
        self.packets.iter().filter(|(n, _)| *n > seen).cloned().collect()
    }

    pub fn clear(&mut self) {
        self.packets.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets_come_out_in_order_and_only_the_last_second_is_kept() {
        let mut f = AudioFeed::default();
        assert_eq!(f.push(vec![1]), 1);
        f.push(vec![2]);
        assert_eq!(f.since(1), vec![(2, vec![2])]);
        for i in 0..100u8 {
            f.push(vec![i]);
        }
        let all = f.since(0);
        assert_eq!(all.len(), MAX_PACKETS);
        assert_eq!((all[0].0, f.last()), (53, 102));
    }
}
